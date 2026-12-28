#!/usr/bin/env python3
"""Static check of the E2E rig declarations. Starts no container.

Each test script under tests/e2e declares the rig it needs in header comments,
which the image entrypoints apply (see "declared rig" in
docker/entrypoint-visual.sh):

    # e2e-timeout: <seconds>     time budget
    # e2e-env: NAME=VALUE        environment the entrypoint exports (repeatable)
    # e2e-config: <file>         SCRIBE_EXTRA_CONFIG, read from <file> beside the script
    # e2e-docker: <arguments>    docker run arguments only the script's recipe can pass
    # e2e-optional: NAME         the script reads NAME but also runs without it

This check fails when:

  * a header is malformed, repeated, misplaced or names a file that is missing;
  * a script mentions a rig variable, or uses something only a rig provides
    (the wire record, the notification recorder, the settings window), without
    declaring it;
  * a recipe disagrees with the script it runs: it passes a variable with a
    different value than the header, the script's own recipe passes anything
    the header does not declare, or it omits the docker arguments the header
    names;
  * the `e2e-all-visual` mapping names a missing recipe, a recipe that runs a
    different script, or does not cover exactly the executable visual scripts;
  * the "declared rig" block differs between the two entrypoints.

Usage:
    tools/check-e2e-rig.py            check; exit 1 with one line per problem
    tools/check-e2e-rig.py --list     print every script with its recipe and rig
    tools/check-e2e-rig.py --json     the same as JSON, for other tooling
"""

import json
import os
import re
import sys

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
E2E = os.path.join(REPO, "tests", "e2e")
ENTRYPOINTS = ("docker/entrypoint-visual.sh", "docker/entrypoint-func.sh")
HEADER_RE = re.compile(r"^# e2e-([a-z]+):[ \t]*(.*?)[ \t]*$")
KINDS = ("timeout", "env", "config", "docker", "optional")
NAME_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
# What a test container may be granted from outside: one namespaced
# capability, or a read-only mount of a file in this repository.
DOCKER_ARG_RES = (
    re.compile(r"^--cap-add NET_ADMIN$"),
    re.compile(r"^-v \./(?P<host>[^: ]+):/[^: ]+:ro$"),
)
# Mentioning one of these says nothing about the rig: every script may set the
# log level, and the image default below is the same for every script.
NOT_A_NEED = {"RUST_LOG", "TEST_TIMEOUT"}
# Things only one rig provides, and the declaration that provides them.
PROVIDED_BY = (
    (re.compile(r"SHARE_WIRE_RECORD|share-wire\.jsonl|SHARE_TAP_CONTROL|share-tap\.(sock|log)"),
     ("SCRIBE_SHARE_TAP", "1"), "the wire tap"),
    (re.compile(r"SCRIBE_NOTIFY_RECORD|SCRIBE_NOTIFY_CONTROL"),
     ("SCRIBE_NOTIFY", "1"), "the notification recorder"),
    (re.compile(r"SCRIBE_SETTINGS_PID|SCRIBE_SETTINGS_LOG"),
     ("SCRIBE_VISUAL_APP", "settings"), "the settings window"),
)
UNMAPPED_VISUAL = {"visual/drag-latency-probe.sh"}

problems = []


def problem(where, message):
    problems.append(f"{where}: {message}")


def read(relative):
    with open(os.path.join(REPO, relative)) as handle:
        return handle.read()


# ── Script headers ───────────────────────────────────────────────────────

class Rig:
    def __init__(self):
        self.timeout = None
        self.env = {}
        self.config = None
        self.docker = []
        self.optional = set()

    def as_dict(self):
        return {"timeout": self.timeout, "env": self.env, "config": self.config,
                "docker": self.docker, "optional": sorted(self.optional)}


def is_preamble(line):
    """Lines allowed before and between headers: blank, comment, the sandbox guard."""
    return not line.strip() or line.startswith("#") or line.startswith('[ "${SCRIBE_E2E_SANDBOX')


def parse_script(relative):
    """Return (rig, body) where body is the script's text without its headers."""
    rig = Rig()
    body = []
    in_preamble = True
    for number, line in enumerate(read(os.path.join("tests/e2e", relative)).split("\n"), 1):
        where = f"tests/e2e/{relative}:{number}"
        match = HEADER_RE.match(line)
        if match is None:
            if line.startswith("# e2e-"):
                problem(where, f"malformed header {line!r}")
            if not is_preamble(line):
                in_preamble = False
            body.append(line)
            continue
        kind, value = match.groups()
        if kind not in KINDS:
            problem(where, f"unknown header `# e2e-{kind}:` (known: {', '.join(KINDS)})")
            continue
        if not in_preamble:
            problem(where, f"`# e2e-{kind}:` must sit in the comment block at the top of the script")
        if kind == "timeout":
            if rig.timeout is not None:
                problem(where, "a second `# e2e-timeout:`")
            if not value.isdigit():
                problem(where, f"`# e2e-timeout:` needs whole seconds, got {value!r}")
            rig.timeout = value
        elif kind == "env":
            name, equals, setting = value.partition("=")
            if not equals or not NAME_RE.match(name):
                problem(where, f"`# e2e-env:` needs NAME=VALUE, got {value!r}")
            elif name in ("TEST_TIMEOUT", "SCRIBE_EXTRA_CONFIG"):
                problem(where, f"{name} has its own header (`# e2e-timeout:` / `# e2e-config:`)")
            elif name in rig.env:
                problem(where, f"{name} is declared twice")
            else:
                rig.env[name] = setting
        elif kind == "config":
            if rig.config is not None:
                problem(where, "a second `# e2e-config:`")
            rig.config = value
            target = os.path.join(E2E, os.path.dirname(relative), value)
            if not os.path.isfile(target):
                problem(where, f"`# e2e-config: {value}` names a file that does not exist")
        elif kind == "docker":
            matched = next((m for m in (p.match(value) for p in DOCKER_ARG_RES) if m), None)
            if matched is None:
                problem(where, f"`# e2e-docker: {value}` is neither `--cap-add NET_ADMIN` nor a "
                               "read-only `-v ./<repo file>:/<path>:ro` mount")
            elif "host" in matched.groupdict() and not os.path.exists(
                    os.path.join(REPO, matched.group("host"))):
                problem(where, f"`# e2e-docker:` mounts ./{matched.group('host')}, which does not exist")
            rig.docker.append(value)
        elif kind == "optional":
            if not NAME_RE.match(value):
                problem(where, f"`# e2e-optional:` needs one variable name, got {value!r}")
            rig.optional.add(value)
    return rig, "\n".join(body)


def executable_scripts():
    found = []
    for directory, _, names in os.walk(E2E):
        for name in names:
            path = os.path.join(directory, name)
            if name.endswith(".sh") and os.access(path, os.X_OK):
                found.append(os.path.relpath(path, E2E))
    return sorted(found)


def check_needs(relative, rig, body, knobs):
    where = f"tests/e2e/{relative}"
    for name in sorted(knobs - NOT_A_NEED):
        if name in rig.env or name in rig.optional:
            continue
        if not re.search(rf"\b{name}\b", body):
            continue
        if re.search(rf"^\s*(export\s+)?{name}=", body, re.M):
            continue  # the script sets it for itself
        problem(where, f"mentions {name} without declaring it (`# e2e-env: {name}=...`, or "
                       f"`# e2e-optional: {name}` if the script also runs without it)")
    for pattern, (name, value), what in PROVIDED_BY:
        if pattern.search(body) and rig.env.get(name) != value:
            problem(where, f"uses {what} without declaring `# e2e-env: {name}={value}`")


# ── Recipes ──────────────────────────────────────────────────────────────

RECIPE_HEAD_RE = re.compile(r"^(@?[a-z_][A-Za-z0-9_-]*)((?:\s+[^:=\s][^:]*)?):(?!=)(.*)$")
ASSIGN_RE = re.compile(r'\b([A-Z][A-Z0-9_]*)=("(?:[^"\\]|\\.)*"|\S+)')


def parse_recipes(text):
    """name -> {"line": n, "params": str, "deps": str, "body": [lines]}."""
    recipes = {}
    current = None
    for number, line in enumerate(text.split("\n"), 1):
        if line.startswith((" ", "\t")):
            if current is not None:
                recipes[current]["body"].append(line.strip())
            continue
        match = RECIPE_HEAD_RE.match(line)
        if match and not line.startswith("#"):
            current = match.group(1).lstrip("@")
            recipes[current] = {"line": number, "params": match.group(2),
                                "deps": match.group(3), "body": []}
        elif line.strip():
            current = None if not line.startswith("#") else current
    return recipes


def split_docker_words(words):
    """Split docker run words into ({NAME: VALUE} from -e, [other arguments])."""
    env, other = {}, []
    tokens = words.split()
    index = 0
    while index < len(tokens):
        token = tokens[index]
        if token in ("-e", "--env") and index + 1 < len(tokens):
            name, equals, value = tokens[index + 1].partition("=")
            if equals:
                env[name] = value
            index += 2
        elif token in ("-v", "--cap-add") and index + 1 < len(tokens):
            other.append(f"{token} {tokens[index + 1]}")
            index += 2
        else:
            other.append(token)
            index += 1
    return env, other


def recipe_runs(recipe):
    """Every (script, env, docker arguments, generic) this recipe runs with literal arguments."""
    runs = []
    for dependency in re.finditer(r'\((e2e-(?:visual|func))\s+"([^"]+)"', recipe["deps"]):
        runs.append((dependency.group(2), {}, [], dependency.group(1)))
    default = re.search(r'\bscript="([^"]+\.sh)"', recipe["params"])
    for line in recipe["body"]:
        if default:
            line = line.replace("{{ script }}", default.group(1))
        invoked = re.search(r"\bjust (e2e-(?:visual|func))(?:-hardened)? +\"?([A-Za-z0-9_./-]+\.sh)\"?", line)
        if invoked:
            prefix = line[:invoked.start()]
            env = {}
            docker = []
            for key, raw in ASSIGN_RE.findall(prefix):
                value = raw[1:-1] if raw.startswith('"') else raw
                if key == "SCRIBE_E2E_DOCKER_ARGS":
                    extra_env, docker = split_docker_words(value)
                    env.update(extra_env)
                else:
                    env[key] = value
            runs.append((invoked.group(2), env, docker, invoked.group(1)))
            continue
        direct = re.search(r"^docker run .* (\S+) /tests/([A-Za-z0-9_./-]+\.sh)$", line)
        if direct:
            env, other = split_docker_words(line[len("docker run "):direct.start(1)])
            docker = [arg for arg in other if arg.startswith(("--cap-add", "-v ./."))]
            runs.append((direct.group(2), env, docker, None))
    return runs


def normalise(script):
    return script if "/" in script or not os.path.isfile(os.path.join(E2E, "visual", script)) \
        else f"visual/{script}"


def check_run(where, script, env, docker, rig, own_recipe):
    for name, value in env.items():
        declared = rig.timeout if name == "TEST_TIMEOUT" else rig.env.get(name)
        if name == "SCRIBE_EXTRA_CONFIG":
            problem(where, f"passes SCRIBE_EXTRA_CONFIG for {script}; declare `# e2e-config:` in the script")
        elif declared is not None and declared != value:
            problem(where, f"passes {name}={value} for {script}, whose header declares {declared}")
        elif declared is None and own_recipe:
            problem(where, f"passes {name}={value} for {script}, which its header does not declare")
    if own_recipe and sorted(docker) != sorted(rig.docker):
        problem(where, f"passes docker arguments {sorted(docker)} for {script}, whose header declares "
                       f"{sorted(rig.docker)}")
    elif not own_recipe:
        for needed in rig.docker:
            if needed not in docker:
                problem(where, f"runs {script} without `{needed}`, which its header declares")


def main(argv):
    mode = argv[1] if len(argv) > 1 else "check"
    if mode not in ("check", "--list", "--json"):
        print(__doc__, file=sys.stderr)
        return 2

    blocks = []
    for entrypoint in ENTRYPOINTS:
        found = re.search(r"^# >>> declared rig\n.*?^# <<< declared rig$", read(entrypoint), re.M | re.S)
        if found is None:
            problem(entrypoint, 'has no "declared rig" block')
        blocks.append(found.group(0) if found else None)
    if blocks[0] != blocks[1]:
        problem(ENTRYPOINTS[1], f'its "declared rig" block differs from {ENTRYPOINTS[0]}')
    image_defaults = set(re.findall(r"([A-Z_0-9]+)=", " ".join(
        re.findall(r'^E2E_IMAGE_DEFAULTS="([^"]*)"', blocks[0] or "", re.M))))

    scripts = executable_scripts()
    rigs, bodies = {}, {}
    for relative in scripts:
        rigs[relative], bodies[relative] = parse_script(relative)
    knobs = {name for rig in rigs.values() for name in rig.env} - image_defaults
    for relative in scripts:
        check_needs(relative, rigs[relative], bodies[relative], knobs)

    justfile = read("justfile")
    recipes = parse_recipes(justfile)
    mapping = dict(re.findall(r"^\s+'(visual/[^|']+)\|([^']+)'$", justfile, re.M))
    cases = dict(re.findall(r"^\s+(func/[A-Za-z0-9_.-]+\.sh\)) just ([a-z0-9-]+)", justfile, re.M))
    own = {script: recipe for script, recipe in mapping.items()}
    own.update({script.rstrip(")"): recipe for script, recipe in cases.items()})

    visual = {s for s in scripts if s.startswith("visual/")} - UNMAPPED_VISUAL
    for script in sorted(visual - set(mapping)):
        problem("justfile", f"{script} is executable but missing from the e2e-all-visual mapping")
    for script in sorted(set(mapping) - visual):
        problem("justfile", f"the e2e-all-visual mapping names {script}, which is not an executable visual script")

    # Only this case arm passes the mapped script. Other recipes run with defaults.
    forwarded = set()
    for arm in re.findall(r'^\s+([a-z0-9|-]+)\)\s+just "\$recipe" "\$script"$', justfile, re.MULTILINE):
        forwarded.update(arm.split("|"))
    runs_by_recipe = {name: recipe_runs(recipe) for name, recipe in recipes.items()}
    for script, recipe in sorted(own.items()):
        where = f"justfile ({recipe})"
        if recipe not in recipes:
            problem("justfile", f"{script} is mapped to `{recipe}`, which is not a recipe")
            continue
        if recipe in forwarded:
            continue
        if not any(normalise(target) == script for target, *_ in runs_by_recipe[recipe]):
            problem(where, f"is mapped to {script} but does not run it")

    for name, runs in sorted(runs_by_recipe.items()):
        where = f"justfile:{recipes[name]['line']} ({name})"
        for target, env, docker, _generic in runs:
            script = normalise(target)
            if script not in rigs:
                problem(where, f"runs {target}, which is not an executable script under tests/e2e")
                continue
            check_run(where, script, env, docker, rigs[script], own.get(script) == name)
    # A script with docker-level needs cannot go through a recipe that hands
    # the generic one whatever script it is given.
    for script, recipe in sorted(own.items()):
        if recipe in forwarded and script in rigs and rigs[script].docker:
            problem("justfile", f"{script} declares `# e2e-docker:` but is mapped to the generic `{recipe}`")
    for script in sorted(set(rigs) - set(own)):
        if rigs[script].docker and not any(
                normalise(target) == script for runs in runs_by_recipe.values() for target, *_ in runs):
            problem(f"tests/e2e/{script}", "declares `# e2e-docker:` but no recipe runs it")

    table = {script: dict(rigs[script].as_dict(), recipe=own.get(script)) for script in scripts}
    if mode == "--json":
        json.dump(table, sys.stdout, indent=2, sort_keys=True)
        print()
    elif mode == "--list":
        for script, row in table.items():
            generic = "e2e-visual" if script.startswith("visual/") else "e2e-func"
            parts = [f"timeout={row['timeout']}"] if row["timeout"] else []
            parts += [f"{name}={value}" for name, value in row["env"].items()]
            parts += [f"config={row['config']}"] if row["config"] else []
            parts += [f"docker[{argument}]" for argument in row["docker"]]
            parts += [f"optional={name}" for name in row["optional"]]
            print(f"{script}\tjust {row['recipe'] or generic + ' ' + script}\t{' '.join(parts) or '-'}")

    if problems:
        for line in problems:
            print(f"e2e rig check: {line}", file=sys.stderr)
        print(f"e2e rig check: FAIL: {len(problems)} problem(s)", file=sys.stderr)
        return 1
    if mode == "check":
        declared = sum(1 for rig in rigs.values()
                       if rig.timeout or rig.env or rig.config or rig.docker)
        print(f"e2e rig check: OK: {len(scripts)} scripts ({declared} declare a rig), "
              f"{len(mapping)} mapped visual scripts, {len(recipes)} recipes")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
