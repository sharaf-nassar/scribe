#!/usr/bin/env python3
"""Regenerate assets/rust-licenses.txt, the native half of the in-app notices.

Collects the license files of every crate the app's Rust library links as a
normal dependency and groups crates that ship the same text. The output uses
Flutter's NOTICES layout: package lines, a blank line, the text, with entries
separated by a rule of 80 dashes. Rerun after changing rust/Cargo.lock.
"""

import json
from pathlib import Path
import subprocess

APP = Path(__file__).resolve().parent
RULE = "-" * 80
NAMES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE")


def main():
    metadata = json.loads(subprocess.check_output([
        "cargo", "metadata", "--format-version", "1", "--locked",
        "--manifest-path", str(APP / "rust/Cargo.toml"),
    ]))
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    linked, pending = set(), [metadata["resolve"]["root"]]
    while pending:
        current = pending.pop()
        if current in linked:
            continue
        linked.add(current)
        pending += [dep["pkg"] for dep in nodes[current]["deps"]
                    if any(kind["kind"] is None for kind in dep["dep_kinds"])]

    texts = {}
    for package in (packages[item] for item in linked):
        label = f"{package['name']} {package['version']}"
        folder = Path(package["manifest_path"]).parent
        files = sorted(path for path in folder.iterdir()
                       if path.is_file() and path.name.upper().startswith(NAMES))
        if not files and package["source"] is None:
            # Scribe's own crates are covered by the repository license.
            files = [APP.parents[1] / "LICENSE"]
        found = [path.read_text(errors="replace") for path in files]
        if not found:
            assert package["license"], f"{label} declares no license at all"
            found = [f"License: {package['license']}\n{package['repository'] or ''}"]
        for text in found:
            text = "\n".join(line.rstrip() for line in text.splitlines()).strip()
            assert f"\n{RULE}\n" not in f"\n{text}\n", f"{label} contains the entry rule"
            texts.setdefault(text, set()).add(label)

    entries = sorted("\n".join(sorted(labels)) + "\n\n" + text for text, labels in texts.items())
    assert len(linked) > 50 and entries, "dependency walk found too little"
    (APP / "assets/rust-licenses.txt").write_text(f"\n{RULE}\n".join(entries) + "\n")
    print(f"{len(linked)} crates, {len(entries)} distinct license texts")


if __name__ == "__main__":
    main()
