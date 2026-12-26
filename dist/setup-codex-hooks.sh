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
import shlex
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


def split_inline_table(text, opener="{"):
    """Split `{ a = 1, b = [2, 3] } tail` into (entries, tail).

    Returns None when the text does not start with an inline table (or, for
    opener "[", an array) that closes within it.
    """
    body = text.lstrip()
    if not body.startswith(opener):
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

# Every event Codex accepts (codex-rs/protocol/src/hooks.rs, HookEventsToml).
HOOK_EVENTS = (
    "PreModelRequest",
    "PostModelRequest",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "Interrupt",
)
HOOK_EVENT_LABELS = {
    "PreModelRequest": "pre_model_request",
    "PostModelRequest": "post_model_request",
    "PreToolUse": "pre_tool_use",
    "PermissionRequest": "permission_request",
    "PostToolUse": "post_tool_use",
    "PreCompact": "pre_compact",
    "PostCompact": "post_compact",
    "SessionStart": "session_start",
    "SessionEnd": "session_end",
    "UserPromptSubmit": "user_prompt_submit",
    "SubagentStart": "subagent_start",
    "SubagentStop": "subagent_stop",
    "Stop": "stop",
    "Interrupt": "interrupt",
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
# Includes the pre-AI-Hook-Channel scripts so old installs migrate cleanly.
SCRIBE_SCRIPTS = (
    "ai-hook-codex.sh",
    "codex-prompt-state.sh",
    "detect-codex-question.sh",
    "codex-task-label.sh",
    "detect-codex-context.sh",
    "codex-hook-common.sh",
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
SCRIBE_COMMANDS = {h["command"] for _, _, hooks in SCRIBE_HOOKS for h in hooks}


def is_scribe_hook(hook):
    cmd = hook.get("command", "")
    if hook.get("type", "command") != "command":
        return False
    if cmd in SCRIBE_COMMANDS:
        return True
    legacy_markers = ("Codex" "State=", "Codex" "Prompt=", "Codex" "TaskLabel")
    if "/dev/tty" in cmd and any(marker in cmd for marker in legacy_markers):
        return True
    try:
        argv = shlex.split(cmd)
    except ValueError:
        return False
    if not argv or os.path.basename(argv[0]) not in SCRIBE_SCRIPTS:
        return False
    # Anything but one plain event name (`stop&&notify`) is the user's edit.
    return len(argv) == 1 or len(argv) == 2 and argv[1].replace("-", "_").isidentifier()


scribe_by_event = {}
for event, matcher, hook_cmds in SCRIBE_HOOKS:
    entry = {"hooks": hook_cmds}
    if matcher is not None:
        entry["matcher"] = matcher
    scribe_by_event.setdefault(event, []).append(entry)


def inline_hooks_present(text):
    # Other spellings (e.g. [hooks] Stop = [...]) cannot be merged by
    # appending array-of-table headers. Never switch them to hooks.json.
    section = ()
    found = False
    for line in toml_lines(text):
        if any_section_header(line):
            header = section_header(line)
            if header is None:
                raise ConfigEditRefused("unreadable table header")
            array, section = header
            if section[0] == "hooks":
                if hook_table_header(line) is not None:
                    found = True
                elif hook_state_key(line) is None and (
                    array or section not in (("hooks",), ("hooks", "state"))
                ):
                    raise ConfigEditRefused("unsupported hook table")
        elif section in ((), ("hooks",), ("hooks", "state")):
            pair = split_key_value(line)
            if pair and (section or pair[0][0] == "hooks"):
                raise ConfigEditRefused("unsupported inline hook or state assignment")
    return found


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


def inline_handlers(line):
    """Return [(source text, handler)] for each table in a `hooks = [...]` line.

    Read with the same helpers as nested handlers, so it also works on a
    Python without tomllib, and kept handlers are written back verbatim.
    """
    def blank(text):
        return not any(strip_toml_comment(part).strip() for part in text.split("\n"))

    parsed = split_inline_table(line[find_unquoted(line, "=") + 1:], "[")
    if parsed is None or not blank(parsed[1]):
        raise ConfigEditRefused("unreadable hook handler array")
    handlers = []
    for entry in parsed[0]:
        if blank(entry):  # a comment after the trailing comma
            continue
        start = find_unquoted(entry, "{")
        table = split_inline_table(entry[start:]) if start != -1 else None
        if table is None or not blank(entry[:start]) or not blank(table[1]):
            raise ConfigEditRefused("unsupported hook handler")
        handler = handler_identity(table[0])
        handlers.append((entry[start:len(entry) - len(table[1])], handler))
    return handlers


def handler_identity(settings):
    """The type and command of one handler, which decide who owns it."""
    handler = {}
    for setting in map(hook_setting, settings):
        if setting and setting[0] in (("command",), ("type",)):
            handler[setting[0][0]] = parse_string_value(setting[1])
    return handler


def strip_scribe_inline_hooks(text, filter_group):
    lines = toml_lines(text)
    output = []
    counts = {event: 0 for event in HOOK_EVENTS}
    idx = 0
    while idx < len(lines):
        event = hook_group_header(lines[idx])
        if event is None:
            if hook_table_header(lines[idx]) is not None:
                raise ConfigEditRefused("hook handler outside its group")
            output.append(lines[idx])
            idx += 1
            continue

        start = idx
        idx += 1
        array_line = None
        handlers = []
        while idx < len(lines) and not any_section_header(lines[idx]):
            pair = split_key_value(lines[idx])
            if pair and pair[0] == ("hooks",):
                if array_line is not None:
                    raise ConfigEditRefused("more than one hook array in one group")
                array_line = idx
                sources = inline_handlers(lines[idx])
                handlers = [handler for _, handler in sources]
            else:
                hook_setting(lines[idx])
            idx += 1
        prefix_end = idx
        blocks = []
        while idx < len(lines) and hook_handler_header(lines[idx], event):
            if array_line is not None:
                raise ConfigEditRefused("both array and nested hook handlers in one group")
            block = idx
            idx += 1
            while idx < len(lines) and not any_section_header(lines[idx]):
                idx += 1
            blocks.append(lines[block:idx])
            handlers.append(handler_identity(lines[block + 1:idx]))

        kept = filter_group(config_path, event, counts[event], handlers)
        counts[event] += 1
        if len(kept) == len(handlers):
            output.extend(lines[start:idx])
        elif kept:
            if array_line is not None:
                lines[array_line] = "hooks = [" + ", ".join(sources[i][0] for i in kept) + "]"
            output.extend(lines[start:prefix_end])
            if blocks:
                for i in kept:
                    output.extend(blocks[i])

    return "\n".join(output).rstrip() + "\n"


def toml_key(key):
    return key if BARE_KEY.fullmatch(key) else toml_value(key)


def toml_value(value):
    if isinstance(value, str):
        return json.dumps(value, ensure_ascii=False)
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return str(value)
    if isinstance(value, list):
        return "[" + ", ".join(toml_value(item) for item in value) + "]"
    if isinstance(value, dict):
        return "{ " + ", ".join(f"{toml_key(key)} = {toml_value(val)}" for key, val in value.items()) + " }"
    raise ConfigEditRefused("unsupported hook value in TOML migration")


def render_inline_entry(event, entry):
    lines = [f"[[hooks.{event}]]"]
    # JSON null is how Codex spells an absent optional field; TOML has none.
    for key, value in entry.items():
        if key != "hooks" and value is not None:
            lines.append(f"{toml_key(key)} = {toml_value(value)}")
    for hook in entry["hooks"]:
        lines.append("")
        lines.append(f"[[hooks.{event}.hooks]]")
        for key, value in hook.items():
            if value is None:
                continue
            lines.append(f"{toml_key(key)} = {toml_value(value)}")
    return "\n".join(lines)


def append_inline_entries(text, entries_by_event):
    chunks = []
    for event in HOOK_EVENTS:
        for entry in entries_by_event.get(event, []):
            chunks.append(render_inline_entry(event, entry))
    if not chunks:
        return text
    return text.rstrip() + "\n\n" + "\n\n".join(chunks) + "\n"


def strip_toml_comment(value):
    idx = find_unquoted(value, "#")
    return value if idx == -1 else value[:idx]


def hook_setting(line):
    # Never decide ownership from a partial command.
    pair = split_key_value(line)
    if "\n" in line or (pair and pair[1].lstrip().startswith(('"' * 3, "'" * 3))):
        raise ConfigEditRefused("multiline hook settings cannot be migrated safely")
    if not pair and strip_toml_comment(line).strip():
        raise ConfigEditRefused("unreadable hook setting")
    return pair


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


def state_enabled(lines):
    for line in lines:
        setting = hook_setting(line)
        if setting and setting[0] == ("enabled",):
            enabled = parse_bool_value(setting[1])
            if enabled is None:
                raise ConfigEditRefused("unsupported hook enabled flag")
            return enabled
    return True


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
        states[key] = state_lines
    return states


def strip_hook_state_blocks(text, keys):
    output = []
    skip = False
    for line in toml_lines(text):
        if any_section_header(line):
            skip = hook_state_key(line) in keys
        if not skip:
            output.append(line)
    return "\n".join(output).rstrip() + "\n"


def trust_entry_position(entry):
    label, group_index, hook_index = entry[0].rsplit(":", 3)[1:]
    return (HOOK_EVENT_ORDER[label], int(group_index), int(hook_index))


def merge_hooks(text, config, inline):
    if not isinstance(config, dict) or not isinstance(config.get("hooks", {}), dict):
        raise ConfigEditRefused("expected a hooks.json object")
    hooks = config.setdefault("hooks", {})
    if inline and (
        set(config) - {"hooks", "version", "description"} or config.get("version", 1) != 1
        or set(hooks) - set(HOOK_EVENTS)
    ):
        raise ConfigEditRefused("unsupported hooks.json fields or events for TOML migration")

    # JSON prepends Scribe; TOML appends it after existing and migrated groups.
    destination = config_path if inline else hooks_path
    next_group = {event: 0 if inline else len(scribe_by_event.get(event, [])) for event in HOOK_EVENTS}
    state = collect_hook_state(text)
    replaced_keys = set()
    user_state = []
    disabled = set()

    def filter_group(source, event, group_index, handlers):
        # State follows the original handler, not a matching hash: identical
        # commands may be independently trusted, disabled or unreviewed.
        if not isinstance(handlers, list):
            raise ConfigEditRefused("expected a hook handler array")
        kept = []
        label = HOOK_EVENT_LABELS[event]
        for index, hook in enumerate(handlers):
            if not isinstance(hook, dict) or not isinstance(hook.get("command", ""), str):
                raise ConfigEditRefused("unsupported hook handler")
            old = f"{source}:{label}:{group_index}:{index}"
            replaced_keys.add(old)
            if is_scribe_hook(hook):
                if not state_enabled(state.get(old, [])):
                    disabled.add(event)
                continue
            new = f"{destination}:{label}:{next_group[event]}:{len(kept)}"
            replaced_keys.add(new)
            if old in state:
                user_state.append((new, state[old]))
            kept.append(index)
        # Codex counts a group without handlers too, so it keeps its index.
        if kept or not handlers:
            next_group[event] += 1
        return kept

    if inline:
        text = strip_scribe_inline_hooks(text, filter_group)
    for event, groups in hooks.items():
        if event not in HOOK_EVENTS:
            continue
        if not isinstance(groups, list):
            raise ConfigEditRefused("expected a list of hook groups")
        users = []
        for index, group in enumerate(groups):
            if not isinstance(group, dict):
                raise ConfigEditRefused("expected a hook group object")
            handlers = group.get("hooks", [])
            kept = filter_group(hooks_path, event, index, handlers)
            if kept or not handlers:
                users.append({**group, "hooks": [handlers[i] for i in kept]})
        hooks[event] = users
    if inline:
        # hooks.json metadata with no TOML field; Codex only displays it.
        if config.get("description"):
            comment = "\n".join(f"# {line}" for line in str(config["description"]).splitlines())
            text = text.rstrip() + "\n\n" + comment + "\n"
        text = append_inline_entries(text, hooks)
        text = append_inline_entries(text, scribe_by_event)
    else:
        for event, entries in scribe_by_event.items():
            hooks[event] = entries + hooks.get(event, [])

    entries = sorted(user_state, key=trust_entry_position)
    for event in HOOK_EVENTS:
        base = next_group[event] if inline else 0
        for offset, group in enumerate(scribe_by_event.get(event, [])):
            for index, hook in enumerate(group["hooks"]):
                key = f"{destination}:{HOOK_EVENT_LABELS[event]}:{base + offset}:{index}"
                replaced_keys.add(key)
                entries.append((key, [
                    f"enabled = {toml_value(event not in disabled)}",
                    f"trusted_hash = {toml_value(command_hook_trusted_hash(event, group, hook))}",
                ]))
    text = strip_hook_state_blocks(text, replaced_keys)
    blocks = [f"[hooks.state.{toml_value(key)}]\n" + "\n".join(lines).rstrip() for key, lines in entries]
    return text.rstrip() + "\n\n" + "\n\n".join(blocks) + "\n"


try:
    config_text, removed_codex_hooks = enable_hooks_feature(original_config_text or "")
    inline = inline_hooks_present(config_text)
    config = json.loads(original_hooks_text) if original_hooks_text is not None else {}
    config_text = merge_hooks(config_text, config, inline)
except (ConfigEditRefused, ValueError) as refusal:
    refuse_config_edit(str(refusal))

problem = config_edit_problem(original_config_text, config_text)
if problem is not None:
    refuse_config_edit(problem)

if inline:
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
    hooks_text = json.dumps(config, indent=2) + "\n"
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
