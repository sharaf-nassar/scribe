"""Exercise the shipped installers twice in a disposable bundle and home."""

import json
import os
from pathlib import Path
import subprocess
import tempfile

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
        assert groups[1:] == [{"matcher": "Bash", "hooks": [USER, custom]}, other]
        assert len(groups[0]["hooks"]) == 1 and str(prefix) in groups[0]["hooks"][0]["command"]

    if tomllib:
        state = tomllib.loads(config.read_text())["hooks"]["state"]
        assert state[f"{path}:stop:0:0"]["enabled"] is False
        assert state[f"{path}:stop:1:0"] == {"enabled": True, "trusted_hash": TRUSTED}
        assert state[f"{path}:stop:1:1"] == {"enabled": False}
        assert f"{path}:stop:2:0" not in state  # same command, never trusted

    for hide_parser in (False, True):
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
[hooks.state."{config}:stop:0:1"]
enabled = false
trusted_hash = "{TRUSTED}"
[hooks.state."{path}:stop:0:0"]
enabled = true
trusted_hash = "{TRUSTED}"
''')
    install("codex", home, prefix, path, config, hide_parser=hide_parser)
    assert not path.exists()
    if tomllib:
        hooks = tomllib.loads(config.read_text())["hooks"]
        assert hooks["Stop"][:-1] == [
            {"matcher": "inline", "hooks": [USER]},
            {"matcher": "nested", "hooks": [{"command": "keep, # []"}]},
            {"matcher": "Bash", "hooks": [USER, custom]},
        ]
        state = {k: v for k, v in hooks["state"].items() if ":stop:" in k}
        assert state.pop(f"{config}:stop:0:0") == {"enabled": False, "trusted_hash": TRUSTED}
        assert state.pop(f"{config}:stop:2:0") == {"enabled": True, "trusted_hash": TRUSTED}
        assert list(state) == [f"{config}:stop:3:0"]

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
    resources = root / "Contents/Resources"
    resources.mkdir(parents=True)
    cli = root / "Contents/MacOS/scribe"
    cli.parent.mkdir()
    cli.write_text("#!/bin/sh\necho skill\n")
    cli.chmod(0o755)
    check(root, resources)
