# Contract: `scribe-hook-helper` CLI

**Scope**: The command-line interface of the shared emitter binary that provider adapter scripts call to send a `HookEvent` to `scribe-server`.

## Invocation form

```text
scribe-hook-helper
  --provider=<claude_code|codex_code>
  --event=<state_changed|session_stopped|state_cleared|prompt_received|task_label_changed|task_label_cleared|context_changed>
  [event-specific flags …]
```

The helper is invoked once per event. It always exits with status 0. It never writes to stdout or stderr.

## Payload transport

Argv carries only fixed, non-secret selectors. Every value-bearing field — prompt text, task label, assistant message, env baseline/delta — travels as a JSON document on **stdin**, selected with `--payload-stdin`:

```sh
printf '%s' "$payload" | scribe-hook-helper --provider=… --event=… --payload-stdin
```

Two reasons, both from audit findings #42–#45:

- `/proc/<pid>/cmdline` is world-readable, so a prompt or an exported secret passed as `--text=`/`--added-json=` was visible to every local account for the lifetime of the process.
- A single argument cannot exceed `MAX_ARG_STRLEN` (128 KiB on Linux). An oversized payload made `execve` fail with `E2BIG`, and because the caller ignores the exit status the whole event vanished with no diagnostic. Measured before/after numbers are in `specs/017-audit-findings-triage/baselines.md`.

Accepted keys, all optional, unknown keys ignored:

| Key | Argv form |
|---|---|
| `state` | `--state` |
| `conversation_id` | `--conversation-id` |
| `text` | none (was `--text`) |
| `label` | none (was `--label`) |
| `fill_percent` | `--fill-percent` |
| `last_message` | none (was `--last-message-file`) |
| `added` (object) | none (was `--added-json`) |
| `removed` (array) | none (was `--removed-json`) |
| `baseline_ready` (bool) | `--baseline-ready` |

The document is drained before any other check, so a caller writing more than a pipe buffer never blocks on a helper that has already decided to bail. It is capped at 8 MiB (an order of magnitude above the server's 512 KiB per-terminal env cap, far below the 64 MiB IPC frame limit) and at 5 s of read time; exceeding either drops the event silently.

**Selectors only on argv.** The four fixed selectors (`--state`, `--conversation-id`, `--fill-percent`, `--baseline-ready`) are still accepted as flags, and the document's key wins when both are given. The five value-bearing flags (`--text`, `--label`, `--last-message-file`, `--added-json`, `--removed-json`) were accepted for a transition period after the stdin transport landed and have been removed: an invocation that passes one fails to parse and exits 0 silently, like any other malformed call. No shipped script has used them since the transport change.

## Common flags

| Flag | Required | Notes |
|---|---|---|
| `--provider=<id>` | yes | One of `AiProvider::id()` values: `claude_code`, `codex_code`. Mapped to `AiProvider` via `AiProvider::from_id` (`ai_state.rs:39`). Unknown value → exit 0 silently. |
| `--event=<id>` | yes | Determines which `HookEventKind` variant to build. See per-event flags below. Unknown value → exit 0 silently. |
| `--payload-stdin` | no | Read the event's value-bearing fields from the stdin JSON document instead of argv. |

## Per-event flags

### `--event=state_changed`

```text
--state=<idle_prompt|processing|waiting_for_input|permission_prompt|error>
[--conversation-id=<string>]
```

| Flag | Required | Notes |
|---|---|---|
| `--state` | yes | Must parse to `AiState`. Unknown → exit 0 silently. |
| `--conversation-id` | no | Opaque string from the AI tool. Truncated at 256 bytes on the server. |

### `--event=session_stopped`

```text
--payload-stdin            # document: {"last_message": "<text>"}
[--conversation-id=<string>]
```

| Field | Required | Notes |
|---|---|---|
| `last_message` (stdin) | yes | The assistant's last-message text; may be empty. Absent → exit 0 silently. |
| `--conversation-id` | no | Same as above. |

The message never lands on disk and never appears in argv. The adapter reads the AI tool's own hook JSON off *its* stdin first, so the helper's stdin is free. (The original `--last-message-file=<path>` hand-off, which the helper read and unlinked, has been removed.)

### `--event=state_cleared`

No event-specific flags.

### `--event=prompt_received`

```text
--payload-stdin            # document: {"text": "<prompt>"}
[--conversation-id=<string>]
```

| Field | Required | Notes |
|---|---|---|
| `text` (stdin) | yes | The user's submitted prompt text. Truncated at `PROMPT_TEXT_CAP_BYTES` (256). Empty or absent → exit 0 silently. |

### `--event=task_label_changed`

```text
--payload-stdin            # document: {"label": "<label>"}
```

| Field | Required | Notes |
|---|---|---|
| `label` (stdin) | yes | The sanitized task label. Truncated at `TASK_LABEL_CAP_BYTES` (256). Empty or absent → exit 0 silently. |

### `--event=task_label_cleared`

No event-specific flags.

### `--event=context_changed`

```text
--fill-percent=<0..100>
```

| Flag | Required | Notes |
|---|---|---|
| `--fill-percent` | yes | Integer percentage. Out-of-range or non-integer → exit 0 silently. |

## Discovery and gating

Before doing any work:

1. Read `SCRIBE_HOOK_SOCK` env var → if unset/empty, **exit 0 silently**.
2. Read `SCRIBE_SESSION_ID` env var → if unset/empty or not a valid UUID-v4, **exit 0 silently**.
3. Parse CLI args → if invalid, **exit 0 silently**.
4. Build `HookEvent` → connect to socket → frame and write → wait for server EOF → **exit 0**.

## I/O policy (HARD CONSTRAINTS — FR-007 through FR-011)

- **stdout**: zero bytes. Never written. (Some AI tool hook events forward stdout to the model context.)
- **stderr**: zero bytes. Never written. (Some AI tool hook events surface stderr to the user.)
- **/dev/tty**: never opened. (FR-010.)
- **exit code**: always 0. (FR-007.)
- **panic / abort**: the binary uses `panic = "abort"` in `Cargo.toml` and a custom panic hook (`std::panic::set_hook`) that swallows panic messages without printing. Worst case: SIGABRT-induced exit 134, never anything that reaches the AI tool's stderr.

## Timeout (FR-012)

- **Total budget**: 100 ms wall-clock, covering connect + write + the server-close wait.
- **Enforcement**: the binary sets a `tokio::time::timeout` around the full I/O sequence. Expiry → drop in-progress operations, exit 0.
- **Rationale**: see [research.md](../research.md) Decision 8.

The EOF wait is intentionally reply-free. It keeps the Unix connection established while macOS performs the server's post-accept `getpeereid` check; exiting immediately after the write can otherwise produce `ENOTCONN` and make the server reject a fully buffered event. Existing servers already close transient hook connections after dispatch, so this adds no wire variant.

## Retries

None. One attempt per invocation. Failed events are lost. The next hook event will retry naturally; tab-indicator UI is eventually-consistent under load.

## Concurrency

Multiple helper processes may run simultaneously (e.g. two hooks fire in quick succession). Each is independent: separate process, separate connection, separate frame. The server-side accept loop handles concurrency.

## Adapter script invocation pattern

Each `dist/ai-hook-<provider>.sh` adapter follows this template:

```sh
#!/bin/sh
# Read stdin JSON, extract fields with python3, exec helper.
# Exit 0 unconditionally; never write to stdout/stderr.

set +e
PAYLOAD="$(python3 -c '<emit {"<field>": …} as JSON>' 2>/dev/null)" || PAYLOAD=""
# … one or more extracts …

printf '%s' "$PAYLOAD" | /usr/share/scribe/scribe-hook-helper \
    --provider=<provider_id> \
    --event=<event_id> \
    --payload-stdin \
    2>/dev/null

# Unreachable; exec replaces this process. But just in case:
exit 0
```

Events with no value-bearing field (`state_changed`, `task_label_cleared`, `context_changed`) keep the plain `exec … </dev/null` form. The `2>/dev/null` is a belt-and-braces guard. The Rust helper never writes to stderr in normal operation; the redirect handles the kernel's own error if `exec` itself fails (e.g. binary missing) and is one of the few cases where the helper isn't yet running.

## Versioning

The helper binary version follows the workspace version (set at build time via `env!("CARGO_PKG_VERSION")`). The helper does NOT advertise its version on the wire because the wire is msgpack-named and naturally schema-tolerant; clients and server upgrade together via Scribe's normal package flow.

## Failure modes (exhaustive)

| Failure | Helper response |
|---|---|
| `SCRIBE_HOOK_SOCK` unset | exit 0 silently |
| `SCRIBE_SESSION_ID` unset / unparseable | exit 0 silently |
| `--provider` unknown | exit 0 silently |
| `--event` unknown | exit 0 silently |
| Missing required flag | exit 0 silently |
| `--state` / `--fill-percent` malformed | exit 0 silently |
| Removed value flag (`--text`, `--label`, `--last-message-file`, `--added-json`, `--removed-json`) | exit 0 silently |
| `--payload-stdin` document malformed / non-UTF-8 / >8 MiB | exit 0 silently |
| `--payload-stdin` writer wedged past 5 s | exit 0 silently |
| Socket connect failed | exit 0 silently |
| Socket write failed mid-frame | exit 0 silently |
| Timeout (100 ms exceeded) | exit 0 silently |
| Server crashed mid-write | exit 0 silently |
| Helper itself panics | abort via custom hook, no stderr |

Every failure mode produces the same observable behavior: exit 0, zero I/O on the standard streams. This is what makes the AI tool's view of "is Scribe installed?" indistinguishable from "is the channel reachable right now?", which in turn makes FR-025 hold uniformly.

## Test surface

- Unit tests in `crates/scribe-hook-helper/src/main.rs` cover: arg parsing, env-var gating, message construction. No I/O in unit tests.
- Integration test in `crates/scribe-server/tests/hook_channel_roundtrip.rs` exec's the real helper binary (cargo bin lookup) against an in-process server.
- `shell_integration.rs`'s `fish_env_payload_survives_empty_and_list_values` drives the shipped fish script under a stub helper that records both argv and stdin, asserting the payload arrives on stdin and no environment value reaches argv.
