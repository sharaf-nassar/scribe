#!/bin/bash
set -euo pipefail
#
# Scribe — Codex Code AI indicator hook setup
#
# Wires Codex's hook system to call `ai-hook-codex.sh` for every state /
# prompt / Stop / context event, replacing the legacy multi-script
# legacy tty-writing install that broke when AI tool hooks lost terminal
# access. Routes through the structured hook channel; see
# specs/003-ai-hook-channel/.
#
# Idempotent: safe to run multiple times. Removes Scribe-owned hook entries
# installed by previous versions before rewriting. Non-Scribe entries are
# preserved.
#
# Usage:
#   setup-codex-hooks.sh

HOOK_SOURCE=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --hook-source)
            HOOK_SOURCE="${2:-}"
            shift 2
            ;;
        --hook-source=*)
            HOOK_SOURCE="${1#--hook-source=}"
            shift
            ;;
        *)
            shift
            ;;
    esac
done

if [[ -n "$HOOK_SOURCE" ]]; then
    if [[ "$HOOK_SOURCE" != /* ]]; then
        if RESOLVED_HOOK_SOURCE=$(cd "$HOOK_SOURCE" 2>/dev/null && pwd -P); then
            HOOK_SOURCE="$RESOLVED_HOOK_SOURCE"
        fi
    fi
    export SCRIBE_INSTALL_PREFIX="$HOOK_SOURCE"
fi

CODEX_DIR="${HOME}/.codex"
CONFIG_TOML="${CODEX_DIR}/config.toml"
HOOKS_JSON="${CODEX_DIR}/hooks.json"

# ── Step 1: Check that Codex is installed ────────────────────────────────
if [[ ! -d "$CODEX_DIR" ]]; then
    echo "Codex directory (~/.codex) not found. Skipping hook setup."
    echo "Install or run Codex first, then re-run: setup-codex-hooks.sh"
    exit 0
fi

# Prelude prepended to every embedded Python step so each config write goes
# through the same crash-safe path.
PYTHON_PRELUDE=$(cat << 'PRELUDE_EOF'
import os
import stat
import tempfile


def atomic_write_text(path, text):
    """Replace path's contents via a same-directory temp file and os.replace.

    A crash between the write and the rename leaves the previous file
    untouched, so an interrupted install can never truncate a config.
    """
    path = os.fspath(path)
    directory = os.path.dirname(path) or "."
    fd, tmp_path = tempfile.mkstemp(dir=directory, prefix=".scribe-tmp-")
    try:
        with os.fdopen(fd, "w") as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        try:
            mode = stat.S_IMODE(os.stat(path).st_mode)
        except FileNotFoundError:
            umask = os.umask(0)
            os.umask(umask)
            mode = 0o666 & ~umask
        os.chmod(tmp_path, mode)
        os.replace(tmp_path, path)
    except BaseException:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
        raise
    try:
        dir_fd = os.open(directory, os.O_RDONLY)
    except OSError:
        return
    try:
        os.fsync(dir_fd)
    except OSError:
        pass
    finally:
        os.close(dir_fd)


def read_text(path):
    """Return the file's contents, or None when it does not exist."""
    path = os.fspath(path)
    if not os.path.isfile(path):
        return None
    with open(path) as handle:
        return handle.read()


def write_text_if_changed(path, text, current):
    """Write text atomically unless it already matches `current`.

    Callers pass the contents they read once at the start of the run, so
    an install that changes nothing skips the write entirely and leaves
    the file's mtime and inode alone.
    """
    if current == text:
        return False
    atomic_write_text(path, text)
    return True
PRELUDE_EOF
)

# Reads a Python program on stdin, prepends the prelude, and runs it.
scribe_python() {
    { printf '%s\n' "$PYTHON_PRELUDE"; cat; } | python3
}

# ── Step 2: Enable Codex hooks and merge Scribe hook entries ─────────────
# config.toml and hooks.json are each read once here, transformed in
# memory, and written at most once at the end of the run, so an install
# that changes nothing leaves both files (mtime and inode included) alone.
scribe_python << 'PYEOF'
import hashlib
import json
import os
import re
import sys

try:
    import tomllib
except ImportError:
    # Python older than 3.11 (Ubuntu 22.04, the macOS system python): the
    # parse-back guard in config_edit_problem is inactive there, and
    # tests/install/fixtures/codex is what pins the edits below.
    tomllib = None

hooks_path = os.path.expanduser("~/.codex/hooks.json")
config_path = os.path.expanduser("~/.codex/config.toml")

original_config_text = read_text(config_path)
original_hooks_text = read_text(hooks_path)

BARE_KEY = re.compile(r"[A-Za-z0-9_-]+")


class ConfigEditRefused(Exception):
    """config.toml is spelled in a way this installer cannot edit safely."""


def string_end(text, start):
    """Skip one TOML string without decoding its contents (TOML 1.1, String)."""
    quote = text[start]
    multiline = text.startswith(quote * 3, start)
    idx = start + (3 if multiline else 1)
    while idx < len(text):
        char = text[idx]
        if char == quote:
            if not multiline:
                return idx + 1
            end = idx + 1
            while end < len(text) and text[end] == quote:
                end += 1
            # One or two quotes may sit immediately inside the closing delimiter.
            if end - idx > 5:
                raise ConfigEditRefused("ambiguous multiline string delimiter")
            if end - idx >= 3:
                return end
            idx = end
        elif char == "\\" and quote == '"':
            if not multiline and text[idx + 1:idx + 2] == "\n":
                break
            idx += 2
        elif char == "\n" and not multiline:
            break
        else:
            idx += 1
    raise ConfigEditRefused("unterminated TOML string")


def find_unquoted(text, targets, start=0):
    """Index of the first target outside TOML strings and comment bodies, or -1."""
    idx = start
    while idx < len(text):
        char = text[idx]
        if char in targets:
            return idx
        if char in "\"'":
            idx = string_end(text, idx)
        elif char == "#":
            idx = text.find("\n", idx)
            if idx == -1:
                break
        else:
            idx += 1
    return -1


def toml_lines(text):
    """Split at TOML newlines outside strings, arrays and inline tables."""
    lines = []
    closers = []
    start = cursor = 0
    while cursor < len(text):
        idx = find_unquoted(text, "[]{}\n", cursor)
        if idx == -1:
            break
        char = text[idx]
        if char in "[{":
            closers.append("]" if char == "[" else "}")
        elif char in "]}":
            if not closers or char != closers.pop():
                raise ConfigEditRefused("unmatched TOML bracket")
        elif not closers:
            lines.append(text[start:idx])
            start = idx + 1
        cursor = idx + 1
    if closers:
        raise ConfigEditRefused("unterminated TOML table or array")
    if start < len(text):
        lines.append(text[start:])
    return lines


def parse_key_path(text):
    """Split a TOML key such as `a . "b.c" . d` into a tuple of its parts.

    Returns None when the text is not one well-formed (dotted) key.
    """
    parts = []
    idx = 0
    while True:
        while idx < len(text) and text[idx] in " \t":
            idx += 1
        if idx >= len(text):
            return None
        if text[idx] == '"':
            end = idx + 1
            while end < len(text) and text[end] != '"':
                end += 2 if text[end] == "\\" else 1
            if end >= len(text):
                return None
            try:
                parts.append(json.loads(text[idx:end + 1]))
            except ValueError:
                return None
            idx = end + 1
        elif text[idx] == "'":
            end = text.find("'", idx + 1)
            if end == -1:
                return None
            parts.append(text[idx + 1:end])
            idx = end + 1
        else:
            match = BARE_KEY.match(text, idx)
            if match is None:
                return None
            parts.append(match.group())
            idx = match.end()
        while idx < len(text) and text[idx] in " \t":
            idx += 1
        if idx >= len(text):
            return tuple(parts)
        if text[idx] != ".":
            return None
        idx += 1


def section_header(line):
    """Return (is_array, key_parts) for a table header line, else None.

    Every header test in this script goes through here, so each one accepts
    the spellings TOML does: indentation, spaces inside the brackets, quoted
    key parts and a trailing comment.
    """
    stripped = strip_toml_comment(line).strip()
    if stripped.startswith("[[") and stripped.endswith("]]"):
        is_array, inner = True, stripped[2:-2]
    elif stripped.startswith("[") and stripped.endswith("]"):
        is_array, inner = False, stripped[1:-1]
    else:
        return None
    parts = parse_key_path(inner)
    if parts is None:
        return None
    return is_array, parts


def any_section_header(line):
    """True for anything shaped like a table header, readable or not.

    Deliberately looser than section_header: this decides where a table
    ends, and a header this script cannot name must still end the table
    before it rather than be swallowed into it.
    """
    stripped = strip_toml_comment(line).strip()
    return stripped.startswith("[") and stripped.endswith("]")


def split_key_value(line):
    """Return (key_parts, value_text) for a `key = value` line, else None."""
    body = strip_toml_comment(line)
    equals = find_unquoted(body, "=")
    if equals == -1:
        return None
    key = parse_key_path(body[:equals])
    if key is None:
        return None
    return key, body[equals + 1:]


def split_inline_table(text):
    """Split `{ a = 1, b = [2, 3] } tail` into (entries, tail).

    Returns None when the text does not start with an inline table that
    closes on the same line.
    """
    body = text.lstrip()
    if not body.startswith("{"):
        return None
    entries = []
    depth = 0
    start = 1
    idx = 0
    while True:
        idx = find_unquoted(body, "{}[],", idx)
        if idx == -1:
            return None
        char = body[idx]
        if char in "{[":
            depth += 1
        elif char in "}]":
            depth -= 1
            if depth == 0:
                last = body[start:idx].strip()
                if last:
                    entries.append(last)
                return entries, body[idx + 1:]
        elif depth == 1:
            entries.append(body[start:idx].strip())
            start = idx + 1
        idx += 1


def edit_inline_features(line):
    """Apply hooks = true inside a root-level `features = { ... }` line."""
    equals = find_unquoted(line, "=")
    parsed = split_inline_table(line[equals + 1:])
    if "\n" in line or parsed is None:
        raise ConfigEditRefused("`features` is not an inline table that closes on its own line")
    entries, tail = parsed
    kept = []
    has_hooks = False
    dropped_alias = False
    changed = False
    for entry in entries:
        pair = split_key_value(entry)
        if pair is None:
            raise ConfigEditRefused("the inline `features` table could not be read")
        key, value = pair
        if key == ("codex_hooks",):
            dropped_alias = True
            changed = True
            continue
        if key == ("hooks",):
            has_hooks = True
            if value.strip() != "true":
                entry = "hooks = true"
                changed = True
        kept.append(entry)
    if not has_hooks:
        kept.append("hooks = true")
        changed = True
    if not changed:
        return line, False
    return f"{line[:equals + 1]} {{ {', '.join(kept)} }}{tail}", dropped_alias


def root_defines_features(lines):
    for line in lines:
        pair = split_key_value(line)
        if pair is not None and pair[0][:1] == ("features",):
            return True
    return False


def edit_root_features(lines):
    """Apply hooks = true to root-level `features.x = ...` / `features = {...}`."""
    output = []
    has_hooks = False
    dropped_alias = False
    insert_at = None
    for line in lines:
        pair = split_key_value(line)
        key = pair[0] if pair is not None else ()
        if key == ("features",):
            has_hooks = True
            line, dropped = edit_inline_features(line)
            dropped_alias = dropped_alias or dropped
        elif key == ("features", "codex_hooks"):
            dropped_alias = True
            insert_at = len(output)
            continue
        elif key[:1] == ("features",):
            if key == ("features", "hooks"):
                has_hooks = True
                if pair[1].strip() != "true":
                    line = "features.hooks = true"
            insert_at = len(output) + 1
        output.append(line)
    if not has_hooks:
        output.insert(insert_at, "features.hooks = true")
    return output, dropped_alias


def edit_features_table(body):
    """Apply hooks = true to the lines between `[features]` and the next header."""
    output = []
    has_hooks = False
    dropped_alias = False
    for line in body:
        pair = split_key_value(line)
        key = pair[0] if pair is not None else ()
        if key == ("codex_hooks",):
            dropped_alias = True
            continue
        if key == ("hooks",):
            has_hooks = True
            if pair[1].strip() != "true":
                line = "hooks = true"
        output.append(line)
    if not has_hooks:
        # After the table's last setting, not after the blank lines and
        # comments that lead into the next table.
        at = len(output)
        while at > 0 and not strip_toml_comment(output[at - 1]).strip():
            at -= 1
        output.insert(at, "hooks = true")
    return output, dropped_alias


def features_tables(lines):
    """(start, end) line ranges of every `[features]` table, header included."""
    headers = [idx for idx, line in enumerate(lines) if any_section_header(line)]
    ranges = []
    for position, idx in enumerate(headers):
        if section_header(lines[idx]) == (False, ("features",)):
            end = headers[position + 1] if position + 1 < len(headers) else len(lines)
            ranges.append((idx, end))
    root_end = headers[0] if headers else len(lines)
    return ranges, root_end


def drop_appended_features_tables(lines):
    """Remove the duplicate table earlier versions of this script appended.

    They matched only a bare `[features]` line, so any other legal spelling
    of the table got a second `[features]` / `hooks = true` block appended,
    which TOML rejects. A later table holding nothing but that one setting
    is that block; anything else is the user's and stays.
    """
    ranges, root_end = features_tables(lines)
    definitions = len(ranges) + (1 if root_defines_features(lines[:root_end]) else 0)
    if definitions < 2:
        return lines
    keep_first = not root_defines_features(lines[:root_end])
    for position, (start, end) in reversed(list(enumerate(ranges))):
        if keep_first and position == 0:
            continue
        settings = [line.strip() for line in lines[start + 1:end] if line.strip()]
        if settings == ["hooks = true"]:
            lines = lines[:start] + lines[end:]
    return lines


def enable_hooks_feature(text):
    """Return (text, dropped_alias) with features.hooks = true applied.

    The features table may be spelled as a `[features]` header (with any
    whitespace, quoting or trailing comment TOML allows), as root-level
    `features.x = ...` dotted keys, or as a root-level inline table. Each is
    edited where it stands; appending a `[features]` table next to one of
    the other spellings would define the table twice.
    """
    lines = drop_appended_features_tables(toml_lines(text))
    ranges, root_end = features_tables(lines)

    if root_defines_features(lines[:root_end]):
        root, dropped_alias = edit_root_features(lines[:root_end])
        lines = root + lines[root_end:]
    elif ranges:
        start, end = ranges[0]
        body, dropped_alias = edit_features_table(lines[start + 1:end])
        lines = lines[:start + 1] + body + lines[end:]
    else:
        if text and not text.endswith("\n"):
            text += "\n"
        if text:
            text += "\n"
        text += "[features]\n"
        text += "hooks = true\n"
        return text, False

    text = "\n".join(lines)
    if lines:
        text += "\n"
    return text, dropped_alias


def user_owned_settings(document):
    """The parts of a parsed config.toml this installer must never change."""
    features = document.get("features")
    rest = {key: value for key, value in document.items() if key not in ("features", "hooks")}
    rest["features"] = {
        key: value
        for key, value in (features.items() if isinstance(features, dict) else ())
        if key not in ("hooks", "codex_hooks")
    }
    return rest


def canonical(value):
    if isinstance(value, dict):
        return "{" + ",".join(
            f"{json.dumps(key)}:{canonical(item)}" for key, item in sorted(value.items())
        ) + "}"
    if isinstance(value, list):
        return "[" + ",".join(canonical(item) for item in value) + "]"
    return repr(value)


def config_edit_problem(original_text, new_text):
    """Why new_text must not replace original_text, or None when it may.

    The edits in this script are line-oriented, so the result is parsed back
    before it is written. A file tomllib already rejects is exempt: it is
    edited as before rather than turning every later install into a failure.
    """
    if tomllib is None:
        return None
    try:
        original = tomllib.loads(original_text or "")
    except ValueError:
        return None
    try:
        updated = tomllib.loads(new_text)
    except ValueError as error:
        return f"the edited file would no longer be valid TOML ({error})"
    features = updated.get("features")
    if not isinstance(features, dict) or features.get("hooks") is not True:
        return "the edit would not leave `hooks = true` under [features]"
    if canonical(user_owned_settings(original)) != canonical(user_owned_settings(updated)):
        return "the edit would change settings outside [features] and [hooks]"
    return None


def refuse_config_edit(reason):
    print(f"  Left {config_path} untouched: {reason}.", file=sys.stderr)
    print("  Scribe's Codex hooks were not installed.", file=sys.stderr)
    sys.exit(1)


def report(path, written):
    if written:
        print(f"  Updated {path}")
    else:
        print(f"  {path} already up to date")


def find_scribe_install_prefix():
    env = os.environ.get("SCRIBE_INSTALL_PREFIX")
    if env and os.path.isdir(env):
        return env
    for p in (
        "/usr/share/scribe",
        "/usr/share/scribe-dev",
        "/usr/local/share/scribe",
        "/usr/local/share/scribe-dev",
        "/Applications/Scribe.app/Contents/Resources",
        "/Applications/Scribe-Dev.app/Contents/Resources",
    ):
        if os.path.isfile(os.path.join(p, "ai-hook-codex.sh")):
            return p
    return "/usr/share/scribe"


install_prefix = find_scribe_install_prefix()
adapter = os.path.join(install_prefix, "ai-hook-codex.sh")

HOOK_EVENTS = (
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "Stop",
)
HOOK_EVENT_LABELS = {
    "PreToolUse": "pre_tool_use",
    "PermissionRequest": "permission_request",
    "PostToolUse": "post_tool_use",
    "PreCompact": "pre_compact",
    "PostCompact": "post_compact",
    "SessionStart": "session_start",
    "SessionEnd": "session_end",
    "UserPromptSubmit": "user_prompt_submit",
    "Stop": "stop",
}
HOOK_EVENT_ORDER = {HOOK_EVENT_LABELS[event]: index for index, event in enumerate(HOOK_EVENTS)}
MATCHER_EVENTS = {
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
    "SessionStart",
}
# Strings that identify a hook entry as Scribe-owned (any version).
# Includes legacy markers so old installs migrate cleanly.
SCRIBE_MARKERS = (
    "ai-hook-codex.sh",
    # Legacy (pre-AI-Hook-Channel install) markers:
    "Codex" "State=",
    "Codex" "Prompt=",
    "Codex" "TaskLabel",
    "codex-prompt-state",
    "detect-codex-question",
    "codex-task-label",
    "detect-codex-context",
    "codex-hook-common",
)

SCRIBE_HOOKS = [
    ("SessionStart", "startup|resume|clear", [
        {"type": "command", "command": f'"{adapter}" session_start'},
    ]),
    ("UserPromptSubmit", None, [
        {"type": "command", "command": f'"{adapter}" user_prompt_submit'},
    ]),
    ("PermissionRequest", None, [
        {"type": "command", "command": f'"{adapter}" permission_request'},
    ]),
    ("PreToolUse", None, [
        {"type": "command", "command": f'"{adapter}" pre_tool_use'},
    ]),
    # One adapter invocation per Codex event: `post_tool_use` and `stop`
    # each carry their state transition *and* the context-percent refresh,
    # which used to be a second `context` registration on the same event.
    ("PostToolUse", None, [
        {"type": "command", "command": f'"{adapter}" post_tool_use', "timeout": 10},
    ]),
    ("Stop", None, [
        {"type": "command", "command": f'"{adapter}" stop', "timeout": 30},
    ]),
    ("SessionEnd", None, [
        {"type": "command", "command": f'"{adapter}" session_end', "timeout": 3},
    ]),
]


def command_is_scribe(cmd):
    return any(marker in cmd for marker in SCRIBE_MARKERS)


def is_scribe_hook(entry):
    for hook in entry.get("hooks", []):
        if command_is_scribe(hook.get("command", "")):
            return True
    return False


def merge_event_hooks(existing_entries, scribe_entries):
    kept = [entry for entry in existing_entries if not is_scribe_hook(entry)]
    return scribe_entries + kept


scribe_by_event = {}
for event, matcher, hook_cmds in SCRIBE_HOOKS:
    entry = {"hooks": hook_cmds}
    if matcher is not None:
        entry["matcher"] = matcher
    scribe_by_event.setdefault(event, []).append(entry)


def parse_hooks_json(text):
    if text is None:
        return {}
    return json.loads(text)


def inline_hooks_present(text):
    return any(hook_table_header(line) is not None for line in toml_lines(text))


def hook_table_header(line):
    """Return (event, is_handler) for `[[hooks.<Event>]]` / `[[hooks.<Event>.hooks]]`."""
    header = section_header(line)
    if header is None or not header[0]:
        return None
    parts = header[1]
    if len(parts) < 2 or parts[0] != "hooks" or parts[1] not in HOOK_EVENTS:
        return None
    if len(parts) == 2:
        return parts[1], False
    if parts[2:] == ("hooks",):
        return parts[1], True
    return None


def hook_group_header(line):
    header = hook_table_header(line)
    if header is None or header[1]:
        return None
    return header[0]


def hook_handler_header(line, event):
    return hook_table_header(line) == (event, True)


def strip_scribe_inline_hooks(text):
    lines = toml_lines(text)
    output = []
    idx = 0
    while idx < len(lines):
        event = hook_group_header(lines[idx])
        if event is None:
            output.append(lines[idx])
            idx += 1
            continue

        group = [lines[idx]]
        idx += 1
        while idx < len(lines):
            if hook_group_header(lines[idx]) is not None:
                break
            if any_section_header(lines[idx]) and not hook_handler_header(lines[idx], event):
                break
            group.append(lines[idx])
            idx += 1

        if not any(command_is_scribe(line) for line in group):
            output.extend(group)
            continue

        prefix = []
        handler_blocks = []
        cursor = 0
        while cursor < len(group):
            if hook_handler_header(group[cursor], event):
                block = [group[cursor]]
                cursor += 1
                while cursor < len(group) and not hook_handler_header(group[cursor], event):
                    block.append(group[cursor])
                    cursor += 1
                handler_blocks.append(block)
            else:
                prefix.append(group[cursor])
                cursor += 1

        kept_blocks = [
            block for block in handler_blocks if not any(command_is_scribe(line) for line in block)
        ]
        if kept_blocks:
            output.extend(prefix)
            for block in kept_blocks:
                output.extend(block)

    return "\n".join(output).rstrip() + "\n"


def toml_value(value):
    if isinstance(value, str):
        return json.dumps(value)
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return str(value)
    if isinstance(value, list):
        return "[" + ", ".join(toml_value(item) for item in value) + "]"
    if isinstance(value, dict):
        return "{ " + ", ".join(f"{key} = {toml_value(val)}" for key, val in value.items()) + " }"
    if value is None:
        return '""'
    return json.dumps(str(value))


def render_inline_entry(event, entry):
    lines = [f"[[hooks.{event}]]"]
    if entry.get("matcher") is not None:
        lines.append(f"matcher = {toml_value(entry['matcher'])}")
    for hook in entry.get("hooks", []):
        lines.append("")
        lines.append(f"[[hooks.{event}.hooks]]")
        for key in ("type", "command", "timeout", "statusMessage", "async"):
            if key in hook:
                lines.append(f"{key} = {toml_value(hook[key])}")
        for key, value in hook.items():
            if key not in {"type", "command", "timeout", "statusMessage", "async"}:
                lines.append(f"{key} = {toml_value(value)}")
    return "\n".join(lines)


def append_inline_entries(text, entries_by_event):
    chunks = []
    for event in HOOK_EVENTS:
        for entry in entries_by_event.get(event, []):
            chunks.append(render_inline_entry(event, entry))
    if not chunks:
        return text
    return text.rstrip() + "\n\n" + "\n\n".join(chunks) + "\n"


def count_inline_groups(text):
    counts = {event: 0 for event in HOOK_EVENTS}
    for line in toml_lines(text):
        event = hook_group_header(line)
        if event is not None:
            counts[event] += 1
    return counts


def parse_toml_scalar(value):
    trimmed = strip_toml_comment(value).strip()
    if trimmed.startswith('"'):
        return json.loads(trimmed)
    if trimmed.startswith("'"):
        end = trimmed.find("'", 1)
        return trimmed[1:end] if end != -1 else trimmed[1:]
    if trimmed == "true":
        return True
    if trimmed == "false":
        return False
    try:
        return int(trimmed)
    except ValueError:
        pass
    try:
        return float(trimmed)
    except ValueError:
        return trimmed


def strip_toml_comment(value):
    idx = find_unquoted(value, "#")
    return value if idx == -1 else value[:idx]


def hook_setting(line):
    # Trust migration needs the decoded scalar; never hash a partial command.
    pair = split_key_value(line)
    if "\n" in line or (pair and pair[1].lstrip().startswith(('"' * 3, "'" * 3))):
        refuse_config_edit("multiline hook settings cannot be migrated safely")
    return pair


def parse_inline_hooks(text):
    hooks_by_event = {event: [] for event in HOOK_EVENTS}
    current_event = None
    current_entry = None
    current_hook = None

    for line in toml_lines(text):
        event = hook_group_header(line)
        if event is not None:
            current_event = event
            current_entry = {"hooks": []}
            current_hook = None
            hooks_by_event[event].append(current_entry)
            continue

        if current_event is not None and hook_handler_header(line, current_event):
            current_hook = {}
            current_entry["hooks"].append(current_hook)
            continue

        if any_section_header(line):
            current_event = None
            current_entry = None
            current_hook = None
            continue

        if current_entry is not None:
            setting = hook_setting(line)
            if setting and len(setting[0]) == 1:
                target = current_hook if current_hook is not None else current_entry
                target[setting[0][0]] = parse_toml_scalar(setting[1])

    return hooks_by_event


def normalized_command_hook(hook):
    normalized = {
        "async": hook.get("async", False),
        "command": hook["command"],
        "timeout": hook.get("timeout", 600),
        "type": "command",
    }
    if hook.get("statusMessage") is not None:
        normalized["statusMessage"] = hook["statusMessage"]
    return normalized


def command_hook_trusted_hash(event, entry, hook):
    identity = {
        "event_name": HOOK_EVENT_LABELS[event],
        "hooks": [normalized_command_hook(hook)],
    }
    if event in MATCHER_EVENTS and entry.get("matcher") is not None:
        identity["matcher"] = entry["matcher"]
    canonical = json.dumps(identity, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return "sha256:" + hashlib.sha256(canonical).hexdigest()


def scribe_trust_entries_for(source_path, hooks_by_event, base_indices=None):
    base_indices = base_indices or {}
    trust_entries = []
    for event in HOOK_EVENTS:
        groups = hooks_by_event.get(event, [])
        if not isinstance(groups, list):
            continue
        for group_offset, entry in enumerate(groups):
            if not isinstance(entry, dict):
                continue
            group_index = base_indices.get(event, 0) + group_offset
            for hook_index, hook in enumerate(entry.get("hooks", [])):
                if not isinstance(hook, dict):
                    continue
                if not command_is_scribe(hook.get("command", "")):
                    continue
                key = f"{source_path}:{HOOK_EVENT_LABELS[event]}:{group_index}:{hook_index}"
                trust_entries.append((key, command_hook_trusted_hash(event, entry, hook)))
    return trust_entries


def scribe_state_keys(source_path, hooks_by_event):
    """Hook-state keys the Scribe hooks occupied *before* this run.

    Consolidating Stop/PostToolUse to one adapter each changes both the
    registered command strings and how many groups Scribe owns per event,
    so the trusted-hash blocks from the previous layout match neither the
    new keys nor the new hashes and would otherwise be left behind
    forever. They are stripped by key, which is exact regardless of how
    the old commands were spelled.
    """
    keys = set()
    if not isinstance(hooks_by_event, dict):
        return keys
    for event in HOOK_EVENTS:
        groups = hooks_by_event.get(event, [])
        if not isinstance(groups, list):
            continue
        for group_index, entry in enumerate(groups):
            if not isinstance(entry, dict):
                continue
            for hook_index, hook in enumerate(entry.get("hooks", [])):
                if not isinstance(hook, dict):
                    continue
                if not command_is_scribe(hook.get("command", "")):
                    continue
                keys.add(f"{source_path}:{HOOK_EVENT_LABELS[event]}:{group_index}:{hook_index}")
    return keys


def prior_trust_entries_for(source_path, hooks_by_event, existing_state, base_indices=None):
    base_indices = base_indices or {}
    trusted_by_hash = {}
    for values in existing_state.values():
        trusted_hash = values.get("trusted_hash")
        if trusted_hash:
            trusted_by_hash.setdefault(trusted_hash, values)

    trust_entries = []
    for event in HOOK_EVENTS:
        groups = hooks_by_event.get(event, [])
        if not isinstance(groups, list):
            continue
        for group_offset, entry in enumerate(groups):
            if not isinstance(entry, dict):
                continue
            group_index = base_indices.get(event, 0) + group_offset
            for hook_index, hook in enumerate(entry.get("hooks", [])):
                if not isinstance(hook, dict) or not hook.get("command"):
                    continue
                if command_is_scribe(hook.get("command", "")):
                    continue
                trusted_hash = command_hook_trusted_hash(event, entry, hook)
                prior_state = trusted_by_hash.get(trusted_hash)
                if prior_state is None:
                    continue
                key = f"{source_path}:{HOOK_EVENT_LABELS[event]}:{group_index}:{hook_index}"
                trust_entries.append((key, trusted_hash, prior_state.get("enabled", True)))
    return trust_entries


def hook_state_key(line):
    header = section_header(line)
    if header is None or header[0]:
        return None
    parts = header[1]
    if len(parts) != 3 or parts[:2] != ("hooks", "state"):
        return None
    return parts[2]


def parse_bool_value(value):
    trimmed = strip_toml_comment(value).strip().lower()
    if trimmed == "true":
        return True
    if trimmed == "false":
        return False
    return None


def parse_string_value(value):
    trimmed = strip_toml_comment(value).strip()
    if trimmed.startswith('"'):
        return json.loads(trimmed)
    if trimmed.startswith("'"):
        end = trimmed.find("'", 1)
        return trimmed[1:end] if end != -1 else trimmed[1:]
    return None


def parse_state_lines(lines):
    values = {}
    for line in lines:
        setting = hook_setting(line)
        if setting is None:
            continue
        key, value = setting
        if key == ("enabled",):
            enabled = parse_bool_value(value)
            if enabled is not None:
                values["enabled"] = enabled
        elif key == ("trusted_hash",):
            trusted_hash = parse_string_value(value)
            if trusted_hash is not None:
                values["trusted_hash"] = trusted_hash
    return values


def collect_hook_state(text):
    states = {}
    lines = toml_lines(text)
    idx = 0
    while idx < len(lines):
        key = hook_state_key(lines[idx])
        if key is None:
            idx += 1
            continue
        idx += 1
        state_lines = []
        while idx < len(lines) and not any_section_header(lines[idx]):
            state_lines.append(lines[idx])
            idx += 1
        states[key] = parse_state_lines(state_lines)
    return states


def strip_hook_state_blocks(text, keys, trusted_hashes=None):
    trusted_hashes = trusted_hashes or set()
    if not keys and not trusted_hashes:
        return text
    lines = toml_lines(text)
    output = []
    idx = 0
    while idx < len(lines):
        key = hook_state_key(lines[idx])
        if key is not None:
            header = lines[idx]
            idx += 1
            state_lines = []
            while idx < len(lines) and not any_section_header(lines[idx]):
                state_lines.append(lines[idx])
                idx += 1
            values = parse_state_lines(state_lines)
            if key in keys or values.get("trusted_hash") in trusted_hashes:
                continue
            output.append(header)
            output.extend(state_lines)
            continue
        output.append(lines[idx])
        idx += 1
    if not output:
        return ""
    return "\n".join(output).rstrip() + "\n"


def append_hook_state_entries(text, trust_entries, existing_state):
    if not trust_entries:
        return text
    blocks = []
    for entry in trust_entries:
        if len(entry) == 3:
            key, trusted_hash, enabled = entry
        else:
            key, trusted_hash = entry
            enabled = existing_state.get(key, {}).get("enabled", True)
        lines = [f"[hooks.state.{json.dumps(key)}]"]
        lines.append(f"enabled = {toml_value(enabled)}")
        lines.append(f"trusted_hash = {toml_value(trusted_hash)}")
        blocks.append("\n".join(lines))
    return text.rstrip() + "\n\n" + "\n\n".join(blocks) + "\n"


def update_hook_trust_state(text, trust_entries, stale_keys=None):
    existing_state = collect_hook_state(text)
    keys = {entry[0] for entry in trust_entries}
    trusted_hashes = {entry[1] for entry in trust_entries}
    text = strip_hook_state_blocks(text, keys | set(stale_keys or ()), trusted_hashes)
    return append_hook_state_entries(text, trust_entries, existing_state)


def trust_entry_position(entry):
    label, group_index, hook_index = entry[0].rsplit(":", 3)[1:]
    return (HOOK_EVENT_ORDER[label], int(group_index), int(hook_index))


try:
    config_text, removed_codex_hooks = enable_hooks_feature(original_config_text or "")
except ConfigEditRefused as refusal:
    refuse_config_edit(str(refusal))

if inline_hooks_present(config_text):
    hooks_json_config = parse_hooks_json(original_hooks_text)
    migrated_by_event = {}
    for event, entries in hooks_json_config.get("hooks", {}).items():
        for entry in entries if isinstance(entries, list) else []:
            if not is_scribe_hook(entry):
                migrated_by_event.setdefault(event, []).append(entry)

    stale_scribe_keys = scribe_state_keys(config_path, parse_inline_hooks(config_text))
    stale_scribe_keys |= scribe_state_keys(hooks_path, hooks_json_config.get("hooks", {}))
    config_text = strip_scribe_inline_hooks(config_text)
    existing_state = collect_hook_state(config_text)
    existing_inline_by_event = parse_inline_hooks(config_text)
    existing_inline_counts = count_inline_groups(config_text)
    scribe_base_indices = count_inline_groups(config_text)
    migrated_base_indices = dict(existing_inline_counts)
    for event, entries in migrated_by_event.items():
        if event in scribe_base_indices and isinstance(entries, list):
            scribe_base_indices[event] += len(entries)
    config_text = append_inline_entries(config_text, migrated_by_event)
    config_text = append_inline_entries(config_text, scribe_by_event)
    trust_entries = []
    trust_entries.extend(prior_trust_entries_for(config_path, existing_inline_by_event, existing_state))
    trust_entries.extend(prior_trust_entries_for(config_path, migrated_by_event, existing_state, migrated_base_indices))
    # A hook migrated out of hooks.json lands behind the inline groups of its
    # event. Writing the carried-over entries in the order the next run will
    # read them back makes this run a fixpoint instead of the next one.
    trust_entries.sort(key=trust_entry_position)
    trust_entries.extend(scribe_trust_entries_for(config_path, scribe_by_event, scribe_base_indices))
    config_text = update_hook_trust_state(config_text, trust_entries, stale_scribe_keys)
    problem = config_edit_problem(original_config_text, config_text)
    if problem is not None:
        refuse_config_edit(problem)
    config_written = write_text_if_changed(config_path, config_text, original_config_text)

    removed_hooks_json = original_hooks_text is not None
    if removed_hooks_json:
        os.remove(hooks_path)

    print("  Enabled [features].hooks = true")
    if removed_codex_hooks:
        print("  Removed deprecated Codex hook feature alias")
    if removed_hooks_json:
        print(f"  Removed {hooks_path} after migrating hooks into config.toml")
    report(config_path, config_written)
    print("  Scribe Codex hooks routed via scribe-hook-helper IPC (inline TOML).")
else:
    config = parse_hooks_json(original_hooks_text)
    stale_scribe_keys = scribe_state_keys(hooks_path, config.get("hooks", {}))
    hooks = config.setdefault("hooks", {})

    for event, scribe_entries in scribe_by_event.items():
        existing = hooks.get(event, [])
        hooks[event] = merge_event_hooks(existing, scribe_entries)

    config["hooks"] = hooks
    hooks_text = json.dumps(config, indent=2) + "\n"

    existing_state = collect_hook_state(config_text)
    trust_entries = []
    trust_entries.extend(prior_trust_entries_for(hooks_path, hooks, existing_state))
    trust_entries.extend(scribe_trust_entries_for(hooks_path, hooks))
    config_text = update_hook_trust_state(config_text, trust_entries, stale_scribe_keys)
    # Checked before either file is written, so a refusal leaves hooks.json
    # and config.toml exactly as they were.
    problem = config_edit_problem(original_config_text, config_text)
    if problem is not None:
        refuse_config_edit(problem)
    hooks_written = write_text_if_changed(hooks_path, hooks_text, original_hooks_text)
    config_written = write_text_if_changed(config_path, config_text, original_config_text)

    print("  Enabled [features].hooks = true")
    if removed_codex_hooks:
        print("  Removed deprecated Codex hook feature alias")
    report(hooks_path, hooks_written)
    report(config_path, config_written)
    print("  Scribe Codex hooks routed via scribe-hook-helper IPC.")
PYEOF

# ── Step 3: Install the generated agent skill ────────────────────────
# `scribe agent skill` renders provider guidance from the CLI's own command
# tree and the live agent-API policy; no authored skill document exists.
# The write is atomic, skipped when the rendered content is unchanged, and
# refused (with a report) when the target exists without the Scribe
# ownership marker. A missing or failing CLI skips the step so hook setup
# never fails because of it.

scribe_python << 'PYEOF'
import os
import shutil
import subprocess
import sys

SKILL_MARKER = "SCRIBE-MANAGED-SKILL"
skill_path = os.path.expanduser("~/.codex/skills/scribe-terminal/SKILL.md")


def find_scribe_cli():
    """Locate the packaged scribe CLI for this install's flavor."""
    env = os.environ.get("SCRIBE_INSTALL_PREFIX")
    if env and os.path.isdir(env):
        prefixes = [env]
    else:
        prefixes = [
            "/usr/share/scribe",
            "/usr/share/scribe-dev",
            "/usr/local/share/scribe",
            "/usr/local/share/scribe-dev",
            "/Applications/Scribe.app/Contents/Resources",
            "/Applications/Scribe-Dev.app/Contents/Resources",
        ]
    candidates = []
    for prefix in prefixes:
        if not os.path.isdir(prefix):
            continue
        # macOS bundles stage the CLI as Contents/MacOS/scribe, next to the
        # Resources directory that holds the hook assets.
        candidates.append(os.path.join(os.path.dirname(prefix), "MacOS", "scribe"))
        flavor = os.path.basename(os.path.normpath(prefix))
        cli = "scribe-dev-cli" if flavor == "scribe-dev" else "scribe"
        candidates.append(os.path.join("/usr/bin", cli))
        candidates.append(os.path.join("/usr/local/bin", cli))
    from_path = shutil.which("scribe")
    if from_path:
        candidates.append(from_path)
    for candidate in candidates:
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return None


def render_skill(cli):
    result = subprocess.run(
        [cli, "agent", "skill"],
        capture_output=True,
        text=True,
        timeout=15,
        check=False,
    )
    if result.returncode != 0 or not result.stdout.strip():
        raise RuntimeError(result.stderr.strip() or f"exit code {result.returncode}")
    return result.stdout


cli = find_scribe_cli()
if cli is None:
    print("  scribe CLI not found; skipping agent skill install.", file=sys.stderr)
    sys.exit(0)

try:
    body = render_skill(cli)
except (OSError, subprocess.SubprocessError, RuntimeError) as error:
    print(
        f"  scribe agent skill failed ({error}); skipping agent skill install.",
        file=sys.stderr,
    )
    sys.exit(0)

skill_text = (
    "---\n"
    "name: scribe-terminal\n"
    'description: "Observe and control the Scribe terminal hosting this '
    "session - list windows and sibling panes, read pane screen text, "
    "dispatch window actions, and write pane input through the scribe "
    "agent CLI, including tabs the user names with a pasted "
    "scribe://tab/<uuid> reference. Use only inside a Scribe pane, when "
    'SCRIBE_SESSION_ID is set; otherwise this skill does not apply."\n'
    "---\n"
    "\n"
    f"<!-- {SKILL_MARKER} -->\n"
    "\n" + body
)

current = read_text(skill_path)
if current is None and os.path.lexists(skill_path):
    print(f"  {skill_path} is not a regular file; leaving it untouched.", file=sys.stderr)
    sys.exit(0)
if current is not None and SKILL_MARKER not in current:
    print(
        f"  {skill_path} was not installed by Scribe; leaving it untouched. "
        "Remove or rename it to let Scribe manage the agent skill.",
        file=sys.stderr,
    )
    sys.exit(0)

os.makedirs(os.path.dirname(skill_path), exist_ok=True)
if write_text_if_changed(skill_path, skill_text, current):
    print(f"  Updated {skill_path}")
else:
    print(f"  {skill_path} already up to date")
PYEOF

echo ""
echo "  Done! Restart Codex sessions for hooks to take effect."
