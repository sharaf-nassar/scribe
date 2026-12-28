"""Exercise the shipped installers twice in a disposable bundle and home."""

import json
import os
import shlex
import subprocess
import tempfile
from pathlib import Path

try:
    import tomllib
except ImportError:
    tomllib = None

DIST = Path(__file__).resolve().parents[2] / "dist"
USER = {"type": "command", "command": "say done"}
TRUSTED = "sha256:db6d1036b16c90c1bf11c92a851449cc3aa08ead98a7a29a5667e36c0b8f8d6b"


def snapshot(*paths):
    return [(p.read_bytes(), p.stat().st_ino, p.stat().st_mtime_ns) if p.exists() else None for p in paths]


def install(tool, home, prefix, *files, refuse=False, hide_parser=False):
    env = dict(os.environ, HOME=str(home))
    if hide_parser:
        (home / "tomllib.py").write_text("raise ImportError\n")
        env["PYTHONPATH"] = str(home)
    before = snapshot(*files)
    for run in range(2):
        result = subprocess.run(
            ["bash", DIST / f"setup-{tool}-hooks.sh", "--hook-source", prefix],
            env=env, capture_output=True, text=True, check=False,
        )
        assert (result.returncode != 0) == refuse, result.stderr
        after = snapshot(*files)
        if run or refuse:
            assert after == before, f"{tool} rewrote files on a refused or repeated install"
        before = after
    return result.stderr


# @lat: [[test#Test Harness#Installer Script Regression Harness]]
def check_repair(home, prefix):
    path = home / ".codex/hooks.json"
    config = path.with_name("config.toml")
    path.unlink(missing_ok=True)
    config.unlink(missing_ok=True)
    install("codex", home, prefix, path, config)
    header = f'[hooks.state."{path}:stop:0:0"]\n'
    disabled = header.rstrip() + " # manual choice\nenabled = false"
    config.write_text(config.read_text().replace(header + "enabled = true", disabled))
    path.unlink()
    install("codex", home, prefix, path, config)
    assert disabled in config.read_text()

    # Codex can record a decision without a hash, which proves no older layout.
    config.write_text("".join(
        line for line in config.read_text().splitlines(keepends=True) if "trusted_hash" not in line
    ))
    install("codex", home, prefix, path, config)
    assert disabled in config.read_text()

    # A user can add another handler alongside an already-trusted adapter.
    hooks = json.loads(path.read_text())
    hooks["hooks"]["Stop"][0]["hooks"].append(USER)
    path.write_text(json.dumps(hooks))
    config.write_text(config.read_text() + f'[hooks.state."{path}:stop:0:1"]\nenabled = false\n')
    install("codex", home, prefix, path, config)
    assert f'[hooks.state."{path}:stop:0:1"]\nenabled = false' in config.read_text()


def check_retry(home, prefix, published):
    path = home / ".codex/hooks.json"
    config = path.with_name("config.toml")
    # An identical, unreviewed command after the disabled one must stay unreviewed.
    path.write_text(json.dumps({"hooks": {"Stop": [{"hooks": [USER]}, {"hooks": [USER]}]}}))
    config.write_text(f'[hooks.state."{path}:stop:0:0"]\nenabled = false\ntrusted_hash = "{TRUSTED}"\n')
    pending = config if published == "json" else path
    before = pending.read_bytes()
    install("codex", home, prefix, path, config)
    expected = config.read_text()
    assert f'[hooks.state."{path}:stop:0:0"]\nenabled = false\ntrusted_hash = "{TRUSTED}"' in expected
    assert ":stop:1:0" not in expected
    assert f'[hooks.state."{path}:stop:2:0"]\nenabled = true' in expected
    pending.write_bytes(before)
    install("codex", home, prefix, path, config)
    assert config.read_text() == expected, f"wrong trust after publishing only {published}"


def check_obsolete(home, prefix):
    path = home / ".codex/hooks.json"
    config = path.with_name("config.toml")
    old = {"type": "command", "command": "/old/ai-hook-codex.sh stop"}
    old_group = {"hooks": [old]}
    groups = [old_group, old_group, {"hooks": [USER]}]
    before = json.dumps({"hooks": {"Stop": groups}})
    path.write_text(before)
    config.write_text(f'[hooks.state."{path}:stop:2:0"] # mine\nenabled = false\ntrusted_hash = "{TRUSTED}"\n')
    install("codex", home, prefix, path, config)
    assert json.loads(path.read_text())["hooks"]["Stop"][1:] == [{"hooks": [USER]}]
    assert f'[hooks.state."{path}:stop:1:0"] # mine\nenabled = false' in config.read_text()
    expected = config.read_bytes()
    path.write_text(before)
    install("codex", home, prefix, path, config)
    assert config.read_bytes() == expected

    # With no hash the same key could now disable the adapter or the user.
    current = json.loads(path.read_text())["hooks"]["Stop"][0]
    path.write_text(json.dumps({"hooks": {"Stop": [current, old_group, {"hooks": [USER]}]}}))
    config.write_text(config.read_text().replace(f'trusted_hash = "{TRUSTED}"\n', ""))
    error = install("codex", home, prefix, path, config, refuse=True)
    assert "Stop" in error and ":stop:1:0" in error


def check_legacy_retry(home, prefix):
    path = home / ".codex/hooks.json"
    config = path.with_name("config.toml")
    group = {"hooks": [{"type": "command", "command": f'"{prefix}/ai-hook-codex.sh" stop', "timeout": 30}]}
    path.write_text(json.dumps({"hooks": {"Stop": [group, {"hooks": [USER]}, {"hooks": [USER]}]}}))
    config.write_text(f'[hooks.state."{path}:stop:0:0"]\nenabled = false\ntrusted_hash = "{TRUSTED}"\n')
    install("codex", home, prefix, path, config)
    assert f'[hooks.state."{path}:stop:1:0"]\nenabled = false\ntrusted_hash = "{TRUSTED}"' in config.read_text()
    assert ":stop:2:0" not in config.read_text()

    # Both identical commands were reviewed, so only Scribe's own slot tells the layouts apart.
    entry = lambda i, on: f'[hooks.state."{path}:stop:{i}:0"]\nenabled = {on}\ntrusted_hash = "{TRUSTED}"\n'
    config.write_text(entry(0, "false") + entry(1, "true"))
    install("codex", home, prefix, path, config)
    text = config.read_text()
    assert f'[hooks.state."{path}:stop:0:0"]\nenabled = true' in text
    assert entry(1, "false") in text and entry(2, "true") in text


def check_unmanaged(home, prefix):
    path = home / ".codex/hooks.json"
    config = path.with_name("config.toml")
    command = {"type": "command", "command": "/usr/share/scribe/ai-hook-codex.sh session_end"}
    groups = [{"hooks": [command]}]
    path.write_text(json.dumps({"hooks": {"Interrupt": groups}}))
    header = f'[hooks.state."{path}:interrupt:0:0"] # manual binding\n'
    config.write_text(header + "enabled = false\n")
    install("codex", home, prefix, path, config)
    assert json.loads(path.read_text())["hooks"]["Interrupt"] == groups
    assert header + "enabled = false" in config.read_text()
    config.write_text("[[hooks.Stop]]\nhooks = []\n" + config.read_text())
    install("codex", home, prefix, path, config, hide_parser=True)
    assert command["command"] in config.read_text()
    assert header.replace(str(path), str(config)) + "enabled = false" in config.read_text()


def check_comments(home, prefix, hide_parser):
    path = home / ".codex/hooks.json"
    config = path.with_name("config.toml")
    path.unlink(missing_ok=True)
    config.write_text(f'''[[hooks.PreToolUse]]
matcher = "Bash"
[[hooks.PreToolUse.hooks]]
command = '/old/ai-hook-codex.sh pre_tool_use'

# About my project
[projects.mine]
trust_level = "trusted"
[hooks.state."{config}:pre_tool_use:0:0"]
enabled = false

# About the UI
[tui]
notifications = true
''')
    install("codex", home, prefix, path, config, hide_parser=hide_parser)
    assert "\n# About my project\n[projects.mine]" in config.read_text()
    assert "\n\n# About the UI\n[tui]" in config.read_text()
    assert 'matcher = "Bash"' not in config.read_text()


def check_linked_files(home, prefix, tool):
    directory = home / f".{tool}"
    files = {"skills/scribe-terminal/SKILL.md": "<!-- SCRIBE-MANAGED-SKILL -->"}
    if tool == "claude":
        files["settings.json"] = "{}"
    else:
        files.update({"hooks.json": "{}", "config.toml": 'model = "gpt-5"'})
    for name, content in files.items():
        path = directory / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.unlink(missing_ok=True)
        target = home / (tool + path.name)
        target.write_bytes(content.encode() + b"\r\n")
        target.chmod(0o600)
        path.symlink_to(os.path.relpath(target, path.parent))
    paths = [directory / name for name in files]
    install(tool, home, prefix, *paths)
    for name, content in files.items():
        path = directory / name
        assert path.is_symlink(), path
        assert path.stat().st_mode & 0o777 == 0o600
        data = path.read_bytes()
        assert data != content.encode() + b"\r\n"
        assert b"\n" not in data.replace(b"\r\n", b""), path

    for path in paths:
        target = path.resolve()
        content = target.read_bytes()
        target.unlink()
        if path.name == "SKILL.md":
            install(tool, home, prefix, *paths)
        else:
            error = install(tool, home, prefix, *paths, refuse=True)
            assert str(path) in error and str(target) in error
        assert path.is_symlink() and not target.exists()
        target.write_bytes(content)
    for path in paths:
        path.unlink()


def check_linked_migration(home, prefix):
    path = home / ".codex/hooks.json"
    config = path.with_name("config.toml")
    path.unlink(missing_ok=True)
    target = home / "dotfiles.json"
    path.symlink_to(target)
    config.write_text('[[hooks.Stop]]\nhooks = [{command = "mine"}]\n')
    meta = {"description": "Migrated hooks", "version": 1}
    groups = {"Interrupt": [{"hooks": [USER]}]}
    before = json.dumps({**meta, "hooks": groups})
    target.write_text(before)
    install("codex", home, prefix, path, config)
    assert path.is_symlink() and json.loads(target.read_text()) == {**meta, "hooks": {}}
    migrated = config.read_bytes()
    assert migrated.count(b"say done") == 1
    # Recreate an interruption between publishing TOML and clearing the link target.
    target.write_text(before)
    install("codex", home, prefix, path, config)
    assert config.read_bytes() == migrated
    assert json.loads(target.read_text()) == {**meta, "hooks": {}}
    # With the hooks in TOML, a link to nothing holds none and is not Scribe's to fix.
    target.unlink()
    config.write_text('[[hooks.Stop]]\nhooks = [{command = "mine"}]\n')
    install("codex", home, prefix, path, config)
    assert "ai-hook-codex.sh" in config.read_text()
    assert path.is_symlink() and not target.exists()
    path.unlink()


def check_claude_commands(home, prefix):
    path = home / ".claude/settings.json"
    path.unlink(missing_ok=True)
    adapter = str(prefix / "ai-hook-claude.sh")
    status = str(prefix / "ai-hook-statusline.sh")
    path.write_text(json.dumps({
        "hooks": {"Stop": [{"hooks": [{"command": adapter + " stop"}]}]},
        "statusLine": {"command": status},
    }))
    install("claude", home, prefix, path)
    settings = json.loads(path.read_text())
    assert len(settings["hooks"]["Stop"]) == 1
    assert shlex.split(settings["hooks"]["Stop"][0]["hooks"][0]["command"]) == [adapter, "stop"]
    assert shlex.split(settings["statusLine"]["command"]) == [status]


def check(home, prefix):
    for tool, filename in (("claude", "settings.json"), ("codex", "hooks.json")):
        directory = home / f".{tool}"
        directory.mkdir()
        path = directory / filename
        config = directory / "config.toml"
        managed = {"type": "command", "command": f"/old/ai-hook-{tool}.sh stop"}
        custom = {"type": "command", "command": f"echo ai-hook-{tool}.sh", "timeout": 7}
        mixed = {"matcher": "Bash", "hooks": [USER, managed, custom]}
        edited = {"type": "command", "command": f"/old/ai-hook-{tool}.sh stop&&notify"}
        other = {"hooks": [USER, {"type": "prompt", "prompt": "keep"}, edited]}
        path.write_text(json.dumps({"hooks": {"Stop": [mixed, other]}}))
        if tool == "codex":
            config.write_text(f'''[hooks.state."{path}:stop:0:0"]
enabled = true
trusted_hash = "{TRUSTED}"
[hooks.state."{path}:stop:0:1"]
enabled = false
[hooks.state."{path}:stop:0:2"]
enabled = false
''')
        install(tool, home, prefix, path, config)
        groups = json.loads(path.read_text())["hooks"]["Stop"]
        if tool == "claude":
            assert groups[1:] == [{"matcher": "Bash", "hooks": [USER, custom]}, other]
            assert len(groups[0]["hooks"]) == 1 and str(prefix) in groups[0]["hooks"][0]["command"]
        else:
            mixed["hooks"][1] = {"type": "command", "command": f'"{prefix}/ai-hook-codex.sh" stop', "timeout": 30}
            assert groups == [mixed, other]

    if tomllib:
        state = tomllib.loads(config.read_text())["hooks"]["state"]
        assert state[f"{path}:stop:0:1"]["enabled"] is False
        assert state[f"{path}:stop:0:0"] == {"enabled": True, "trusted_hash": TRUSTED}
        assert state[f"{path}:stop:0:2"] == {"enabled": False}
        assert f"{path}:stop:1:0" not in state  # same command, never trusted

    check_repair(home, prefix)
    for published in ("json", "toml"):
        check_retry(home, prefix, published)
    check_obsolete(home, prefix)
    check_legacy_retry(home, prefix)
    check_unmanaged(home, prefix)
    check_linked_migration(home, prefix)
    check_claude_commands(home, prefix)
    for tool in ("claude", "codex"):
        check_linked_files(home, prefix, tool)

    for hide_parser in (False, True):
        check_comments(home, prefix, hide_parser)
        check_inline(home, prefix, path, config, mixed, custom, hide_parser)

    path.write_text(json.dumps({"hooks": {"Stop": [mixed]}}))
    config.write_text('[hooks]\nStop = [{hooks = [{command = "keep"}]}]\n')
    install("codex", home, prefix, path, config, refuse=True)
    config.write_text('[[hooks.Stop]]\n[[hooks.Stop.hooks]]\ncommand = "keep"\n')
    path.write_text(json.dumps({"hooks": {"UnknownEvent": [other]}}))
    install("codex", home, prefix, path, config, refuse=True)


def check_inline(home, prefix, path, config, mixed, custom, hide_parser):
    """hooks.json merged into inline TOML, with and without Python's tomllib."""
    path.write_text(json.dumps({"hooks": {"Stop": [mixed]}}))
    config.write_text(f'''[[hooks.Stop]] # on completion
matcher = 'inline'
hooks = [
  {{type="command",command="/old/ai-hook-codex.sh stop"}}, # ours, ]
  {{type="command",command="say done"}}, # theirs
]
[[hooks.Stop]]
matcher = 'nested'
[[hooks.Stop.hooks]]
command = '/old/ai-hook-codex.sh stop'
[[hooks.Stop.hooks]] # ai-hook-codex.sh is only in this comment
command = 'keep, # []'
[hooks.state."{config}:stop:0:1"] # keep disabled
enabled = false
trusted_hash = "{TRUSTED}"
[hooks.state."{path}:stop:0:0"]
enabled = true
trusted_hash = "{TRUSTED}"
''')
    install("codex", home, prefix, path, config, hide_parser=hide_parser)
    assert not path.exists()
    assert 'command="say done"}, # theirs' in config.read_text()
    assert f'[hooks.state."{config}:stop:0:1"] # keep disabled' in config.read_text()
    if tomllib:
        hooks = tomllib.loads(config.read_text())["hooks"]
        assert hooks["Stop"] == [
            {"matcher": "inline", "hooks": [mixed["hooks"][1], USER]},
            {"matcher": "nested", "hooks": [{"command": "keep, # []"}]},
            {"matcher": "Bash", "hooks": [USER, custom]},
        ]
        state = {k: v for k, v in hooks["state"].items() if ":stop:" in k}
        assert state.pop(f"{config}:stop:0:1") == {"enabled": False, "trusted_hash": TRUSTED}
        assert state.pop(f"{config}:stop:2:0") == {"enabled": True, "trusted_hash": TRUSTED}
        assert list(state) == [f"{config}:stop:0:0"]

    # Documented Codex settings Scribe does not use must not block the install.
    path.write_text(json.dumps({
        "description": "My hooks",
        "hooks": {"Interrupt": [{"matcher": None, "hooks": [USER]}], "Stop": [{"matcher": "empty"}]},
    }))
    config.write_text('''[[hooks.SubagentStop]]
hooks = [{type="command",command="say done"}]
''')
    install("codex", home, prefix, path, config, hide_parser=hide_parser)
    assert "# My hooks\n" in config.read_text()
    if tomllib:
        hooks = tomllib.loads(config.read_text())["hooks"]
        assert hooks["SubagentStop"] == hooks["Interrupt"] == [{"hooks": [USER]}]
        assert hooks["Stop"][0] == {"matcher": "empty"}
        assert f"{config}:stop:1:0" in hooks["state"]


with tempfile.TemporaryDirectory() as scratch:
    root = Path(scratch)
    resources = root / "My App/Contents/Resources"
    resources.mkdir(parents=True)
    cli = root / "My App/Contents/MacOS/scribe"
    cli.parent.mkdir()
    cli.write_text("#!/bin/sh\necho skill\n")
    cli.chmod(0o755)
    check(root, resources)
