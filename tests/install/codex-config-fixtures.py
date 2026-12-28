#!/usr/bin/env python3
"""Golden-fixture regression tests for dist/setup-codex-hooks.sh.

Each directory under tests/install/fixtures/codex/ is one starting state of
~/.codex and the state the installer must leave behind:

    config.in        ~/.codex/config.toml before the run   (absent: no file)
    hooks.in         ~/.codex/hooks.json before the run    (absent: no file)
    config.expected  ~/.codex/config.toml after the run    (absent: no file)
    hooks.expected   ~/.codex/hooks.json after the run     (absent: no file)
    refused          marker file: the installer must refuse, exit non-zero
                     and leave both files untouched; optional text names
                     the expected diagnostic

The fixture files are not named *.toml / *.json on purpose: several hold
spellings a formatter would normalise away, and those spellings are the test.

Paths vary per run, so fixtures spell the temporary home as @HOME@ and the
install prefix as @PREFIX@. A Scribe hook's trusted hash covers its command,
which contains the prefix, so every hash the installer computes itself (any
hash that was not already in the input) is compared as @SCRIBE@.

For every fixture the installer runs twice. The first run is compared with
the expected files. Where Python has tomllib (3.11+) the result must also
parse, keep everything outside [features] and [hooks] as it was, and name
the right hook in every trust entry. The second run must change nothing:
same inode and mtime for both files. On 3.11+ repeat with tomllib hidden
from the installer, keeping the real parser available to check its output.

Usage:
    codex-config-fixtures.py <repo-root>            run every fixture
    codex-config-fixtures.py <repo-root> --update   rewrite the expected files
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

try:
    import tomllib
except ImportError:  # Python < 3.11: text comparison only.
    tomllib = None

HASH_RE = re.compile(r"sha256:[0-9a-f]{64}")
EVENT_BY_LABEL = {
    "pre_tool_use": "PreToolUse",
    "permission_request": "PermissionRequest",
    "post_tool_use": "PostToolUse",
    "pre_compact": "PreCompact",
    "post_compact": "PostCompact",
    "session_start": "SessionStart",
    "session_end": "SessionEnd",
    "user_prompt_submit": "UserPromptSubmit",
    "stop": "Stop",
}
SCRIBE_ADAPTER = "ai-hook-codex.sh"
REGISTERED_SCRIBE_HOOKS = 7


class Failure(Exception):
    pass


def read(path):
    if not os.path.isfile(path):
        return None
    with open(path) as handle:
        return handle.read()


def identity(path):
    try:
        info = os.stat(path)
    except FileNotFoundError:
        return None
    return (info.st_ino, info.st_mtime_ns, info.st_size)


def run_installer(repo_root, home, prefix, module_dir):
    env = {key: value for key, value in os.environ.items() if key != "SCRIBE_INSTALL_PREFIX"}
    env["HOME"] = home
    if module_dir:
        env["PYTHONPATH"] = module_dir
    return subprocess.run(
        ["bash", os.path.join(repo_root, "dist", "setup-codex-hooks.sh"), "--hook-source", prefix],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )


def normalise(text, home, prefix, input_hashes):
    if text is None:
        return None
    text = text.replace(prefix, "@PREFIX@").replace(home, "@HOME@")
    return HASH_RE.sub(lambda m: m.group(0) if m.group(0) in input_hashes else "sha256:@SCRIBE@", text)


def without_installer_owned(document):
    """The parts of a parsed config.toml the installer must never change."""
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
        return "{" + ",".join(f"{json.dumps(k)}:{canonical(v)}" for k, v in sorted(value.items())) + "}"
    if isinstance(value, list):
        return "[" + ",".join(canonical(item) for item in value) + "]"
    return repr(value)


def check_semantics(config_in, config_out, hooks_out, home, input_hashes):
    """Parse the result and check what a text comparison cannot."""
    try:
        document = tomllib.loads(config_out)
    except tomllib.TOMLDecodeError as error:
        raise Failure(f"config.toml is not valid TOML after the run: {error}") from error
    if document.get("features", {}).get("hooks") is not True:
        raise Failure("features.hooks is not true after the run")

    try:
        before = tomllib.loads(config_in or "")
    except tomllib.TOMLDecodeError:
        before = None  # the fixture starts from a file TOML rejects
    if before is not None and canonical(without_installer_owned(before)) != canonical(
        without_installer_owned(document)
    ):
        raise Failure("settings outside [features] and [hooks] changed")

    config_path = os.path.join(home, ".codex", "config.toml")
    hooks_path = os.path.join(home, ".codex", "hooks.json")
    sources = {
        config_path: {
            key: value for key, value in document.get("hooks", {}).items() if key != "state"
        },
        hooks_path: json.loads(hooks_out).get("hooks", {}) if hooks_out is not None else {},
    }

    # Every trust entry must point at a hook that exists. The keys are
    # positional, so an off-by-one silently trusts or untrusts the wrong
    # command: a hash this run computed must sit on a Scribe hook, and a hash
    # carried over from the input must sit on somebody else's.
    trusted = set()
    for key, state in document.get("hooks", {}).get("state", {}).items():
        source, label, group, index = key.rsplit(":", 3)
        try:
            hook = sources[source][EVENT_BY_LABEL[label]][int(group)]["hooks"][int(index)]
        except (KeyError, IndexError, ValueError, TypeError) as error:
            raise Failure(f"trust entry {key} names no registered hook") from error
        trusted_hash = str(state.get("trusted_hash"))
        if not isinstance(state.get("enabled"), bool) or not HASH_RE.fullmatch(trusted_hash):
            raise Failure(f"trust entry {key} is malformed")
        is_scribe = SCRIBE_ADAPTER in hook.get("command", "")
        if is_scribe == (trusted_hash in input_hashes):
            owner = "a Scribe hook" if is_scribe else "a hook Scribe does not own"
            raise Failure(f"trust entry {key} puts the wrong hash on {owner}")
        trusted.add(key)

    scribe_hooks = 0
    for source, events in sources.items():
        for event, groups in events.items():
            label = next((l for l, e in EVENT_BY_LABEL.items() if e == event), None)
            for group_index, group in enumerate(groups):
                for hook_index, hook in enumerate(group.get("hooks", [])):
                    if SCRIBE_ADAPTER not in hook.get("command", ""):
                        continue
                    scribe_hooks += 1
                    if f"{source}:{label}:{group_index}:{hook_index}" not in trusted:
                        raise Failure(f"Scribe {event} hook in {source} has no trust entry")
    if scribe_hooks != REGISTERED_SCRIBE_HOOKS:
        raise Failure(f"{scribe_hooks} Scribe hooks registered, expected {REGISTERED_SCRIBE_HOOKS}")


def run_case(repo_root, case_dir, update, without_tomllib):
    scratch = tempfile.mkdtemp(prefix="scribe-codex-fixture-")
    try:
        module_dir = None
        if without_tomllib:
            module_dir = scratch
            with open(os.path.join(module_dir, "tomllib.py"), "w") as handle:
                handle.write("raise ImportError('no tomllib in this fixture')\n")
        home = os.path.join(scratch, "home")
        prefix = os.path.join(scratch, "Contents", "Resources")
        codex = os.path.join(home, ".codex")
        os.makedirs(codex)
        os.makedirs(prefix)
        # A bundle-shaped prefix with its own CLI keeps the installer's skill
        # step away from whatever `scribe` this machine has installed.
        cli = os.path.join(scratch, "Contents", "MacOS", "scribe")
        os.makedirs(os.path.dirname(cli))
        with open(cli, "w") as handle:
            handle.write("#!/bin/sh\nprintf '# Scribe agent control\\n'\n")
        os.chmod(cli, 0o755)
        config_path = os.path.join(codex, "config.toml")
        hooks_path = os.path.join(codex, "hooks.json")

        inputs = {}
        for name, target in (("config.in", config_path), ("hooks.in", hooks_path)):
            template = read(os.path.join(case_dir, name))
            if template is not None:
                inputs[target] = template.replace("@HOME@", home).replace("@PREFIX@", prefix)
                with open(target, "w") as handle:
                    handle.write(inputs[target])
        input_hashes = set(HASH_RE.findall("".join(inputs.values())))
        refusal = read(os.path.join(case_dir, "refused"))
        before = (identity(config_path), identity(hooks_path))

        first = run_installer(repo_root, home, prefix, module_dir)
        if refusal is not None:
            if first.returncode == 0:
                raise Failure("the installer accepted a config it must refuse")
            if read(config_path) != inputs.get(config_path) or read(hooks_path) != inputs.get(
                hooks_path
            ):
                raise Failure("a refused run still changed ~/.codex")
            if (identity(config_path), identity(hooks_path)) != before:
                raise Failure("a refused run still replaced a file")
            if f"Left {config_path} untouched" not in first.stderr or refusal.strip() not in first.stderr:
                raise Failure(f"missing refusal diagnostic: {first.stderr.strip()}")
            return
        if first.returncode != 0:
            raise Failure(f"installer exited {first.returncode}: {first.stderr.strip()}")

        config_out = read(config_path)
        hooks_out = read(hooks_path)
        actual = {
            "config.expected": normalise(config_out, home, prefix, input_hashes),
            "hooks.expected": normalise(hooks_out, home, prefix, input_hashes),
        }
        if update:
            for name, text in actual.items():
                path = os.path.join(case_dir, name)
                if text is None:
                    if os.path.exists(path):
                        os.remove(path)
                else:
                    with open(path, "w") as handle:
                        handle.write(text)
        else:
            for name, text in actual.items():
                expected = read(os.path.join(case_dir, name))
                if text != expected:
                    raise Failure(
                        f"{name} differs from the installer's output:\n"
                        f"--- expected\n{expected}\n--- actual\n{text}"
                    )

        if tomllib is not None:
            check_semantics(inputs.get(config_path), config_out, hooks_out, home, input_hashes)

        before = (identity(config_path), identity(hooks_path))
        second = run_installer(repo_root, home, prefix, module_dir)
        if second.returncode != 0:
            raise Failure(f"second run exited {second.returncode}: {second.stderr.strip()}")
        if (identity(config_path), identity(hooks_path)) != before:
            raise Failure("a second run rewrote a file the first run had already settled")
        if read(config_path) != config_out or read(hooks_path) != hooks_out:
            raise Failure("a second run changed file contents")
    finally:
        shutil.rmtree(scratch, ignore_errors=True)


def main(argv):
    if len(argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    repo_root = os.path.realpath(argv[1])
    update = "--update" in argv[2:]
    fixtures = os.path.join(repo_root, "tests", "install", "fixtures", "codex")
    failures = 0
    modes = (False, True) if tomllib is not None else (True,)
    for name in sorted(os.listdir(fixtures)):
        case_dir = os.path.join(fixtures, name)
        if not os.path.isdir(case_dir):
            continue
        for without_tomllib in modes:
            mode = "without tomllib" if without_tomllib else "with tomllib"
            try:
                run_case(repo_root, case_dir, update and without_tomllib == modes[0], without_tomllib)
            except Failure as failure:
                print(f"FAIL: Codex installer fixture '{name}' ({mode}): {failure}")
                failures += 1
            else:
                print(f"PASS: Codex installer fixture '{name}' ({mode})")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
