#!/bin/bash
set -euo pipefail
#
# Scribe — Claude Code AI indicator hook setup
#
# Wires Claude Code's hook system to call `ai-hook-claude.sh` for every
# state/prompt/Stop event, and registers `ai-hook-statusline.sh` as the
# statusLine subprocess. Replaces the OSC-over-/dev/tty hooks that broke
# in Claude Code v2.1.139 (intentional TTY detachment from hook subprocs).
#
# All Scribe hook commands resolve at runtime to:
#   <install_prefix>/ai-hook-claude.sh <event-name>
# where <install_prefix> is the --hook-source directory, else whatever
# SCRIBE_INSTALL_PREFIX points to, else /usr/share/scribe,
# /usr/share/scribe-dev or the macOS bundle Resources directory.
#
# Idempotent: safe to run multiple times. Removes Scribe-owned hooks
# installed by previous versions before rewriting. Non-Scribe hooks
# (quill, plugins, the user's own) are preserved untouched.
#
# Usage:
#   setup-claude-hooks.sh [--hook-source DIR]

# Same parsing as setup-codex-hooks.sh: postinst, the macOS startup repair
# and `just setup-claude` all name the install prefix with --hook-source.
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

CLAUDE_DIR="${HOME}/.claude"
SETTINGS="${CLAUDE_DIR}/settings.json"

# ── Step 1: Check that Claude Code is installed ─────────────────────────
if [[ ! -d "$CLAUDE_DIR" ]]; then
    echo "Claude Code directory (~/.claude) not found. Skipping hook setup."
    echo "Install Claude Code first, then re-run: setup-claude-hooks.sh"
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

# ── Step 2: Merge Scribe hooks into settings.json ──────────────────────
# settings.json is read once, transformed in memory, and rewritten only
# when the rendered result differs from what was read.
# All hook commands point at ai-hook-claude.sh in the install prefix.
# Removes legacy `printf > /dev/tty` Scribe hooks and the obsolete
# detect-claude-question.sh Stop hook before inserting the new entries.

scribe_python << 'PYEOF'
import json
import os
import shlex
import sys

settings_path = os.path.expanduser("~/.claude/settings.json")


def find_scribe_install_prefix():
    """Locate the directory containing ai-hook-claude.sh and ai-hook-statusline.sh."""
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
        if os.path.isfile(os.path.join(p, "ai-hook-claude.sh")):
            return p
    return "/usr/share/scribe"


install_prefix = find_scribe_install_prefix()
adapter = os.path.join(install_prefix, "ai-hook-claude.sh")
statusline = os.path.join(install_prefix, "ai-hook-statusline.sh")

# Each tuple: (event, matcher_or_None, list-of-hook-command-dicts).
SCRIBE_HOOKS = [
    ("Notification", "permission_prompt", [
        {"type": "command", "command": f"{adapter} permission_prompt"},
    ]),
    ("Notification", "error", [
        {"type": "command", "command": f"{adapter} error"},
    ]),
    ("PreToolUse", "AskUserQuestion", [
        {"type": "command", "command": f"{adapter} pre_ask_user_question"},
    ]),
    ("PostToolUse", "AskUserQuestion", [
        {"type": "command", "command": f"{adapter} post_ask_user_question"},
    ]),
    ("UserPromptSubmit", None, [
        {"type": "command", "command": f"{adapter} user_prompt_submit"},
    ]),
    ("Stop", None, [
        {"type": "command", "command": f"{adapter} stop"},
    ]),
    ("SessionEnd", None, [
        {"type": "command", "command": f"{adapter} session_end"},
    ]),
]
SCRIBE_COMMANDS = {h["command"] for _, _, hooks in SCRIBE_HOOKS for h in hooks}


def is_scribe_hook(hook):
    if not isinstance(hook, dict) or not isinstance(hook.get("command", ""), str):
        sys.exit(f"Left {settings_path} untouched: unsupported hook handler")
    cmd = hook.get("command", "")
    if hook.get("type", "command") != "command":
        return False
    # Claude's managed command historically used an unquoted bundle path.
    if cmd in SCRIBE_COMMANDS:
        return True
    if "ClaudeState=" in cmd and "/dev/tty" in cmd:
        return True
    try:
        argv = shlex.split(cmd)
    except ValueError:
        return False
    scripts = ("ai-hook-claude.sh", "detect-claude-question.sh")
    if not argv or os.path.basename(argv[0]) not in scripts:
        return False
    # Anything but one plain event name (`stop&&notify`) is the user's edit.
    return len(argv) == 1 or len(argv) == 2 and argv[1].isidentifier()


def merge_event_hooks(existing_entries, scribe_entries):
    merged = list(scribe_entries)
    if not isinstance(existing_entries, list):
        sys.exit(f"Left {settings_path} untouched: expected a list of hook groups")
    for entry in existing_entries:
        if not isinstance(entry, dict) or not isinstance(entry.get("hooks"), list):
            sys.exit(f"Left {settings_path} untouched: expected a list of hook handlers")
        kept = [hook for hook in entry["hooks"] if not is_scribe_hook(hook)]
        if kept or not entry["hooks"]:
            merged.append({**entry, "hooks": kept})
    return merged


original_settings_text = read_text(settings_path)
settings = json.loads(original_settings_text) if original_settings_text is not None else {}

hooks = settings.setdefault("hooks", {})

scribe_by_event: dict[str, list] = {}
for event, matcher, hook_cmds in SCRIBE_HOOKS:
    entry: dict = {"hooks": hook_cmds}
    if matcher is not None:
        entry["matcher"] = matcher
    scribe_by_event.setdefault(event, []).append(entry)

for event, scribe_entries in scribe_by_event.items():
    existing = hooks.get(event, [])
    hooks[event] = merge_event_hooks(existing, scribe_entries)

settings["hooks"] = hooks

# ── statusLine ───────────────────────────────────────────────────────
# Remove any Scribe-owned statusLine before re-inserting so a path move
# (e.g. switching from scribe-claude-statusline.sh to ai-hook-statusline.sh)
# updates cleanly.
existing_sl = settings.get("statusLine")
if isinstance(existing_sl, dict):
    cmd = existing_sl.get("command", "")
    if cmd.endswith("scribe-claude-statusline.sh") or cmd.endswith("ai-hook-statusline.sh"):
        settings.pop("statusLine", None)

existing_sl = settings.get("statusLine")
if existing_sl is None:
    settings["statusLine"] = {
        "type": "command",
        "command": statusline,
        "padding": 0,
    }
elif isinstance(existing_sl, dict) and existing_sl.get("command", "").endswith(
    ("scribe-claude-statusline.sh", "ai-hook-statusline.sh")
):
    existing_sl["command"] = statusline
    existing_sl.setdefault("type", "command")
    existing_sl.setdefault("padding", 0)
else:
    print(
        "scribe: leaving custom statusLine intact; "
        "Claude context % will not be displayed unless you point statusLine at "
        + statusline,
        file=sys.stderr,
    )

settings_text = json.dumps(settings, indent=2) + "\n"
if write_text_if_changed(settings_path, settings_text, original_settings_text):
    print(f"  Updated {settings_path}")
else:
    print(f"  {settings_path} already up to date")
print("  Scribe Claude Code hooks now route via scribe-hook-helper IPC.")
PYEOF

# ── Step 3: Install the generated agent skill ───────────────────────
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
skill_path = os.path.expanduser("~/.claude/skills/scribe-terminal/SKILL.md")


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
echo "  Done! Restart Claude Code for hooks to take effect."
