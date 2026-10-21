#!/usr/bin/env python3
"""Check the probe's APK packaging and native-library alignment, without installing."""

import argparse
import hashlib
import os
from pathlib import Path
import re
import subprocess
import tempfile
import zipfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", default=os.environ.get("ANDROID_HOME"))
    parser.add_argument("--app", type=Path, default=Path(__file__).parent / "app")
    parser.add_argument("--library", default="libscribe_mobile_bridge.so")
    args = parser.parse_args()
    if not args.sdk:
        parser.error("set ANDROID_HOME or pass --sdk")
    sdk = Path(args.sdk)
    readelf = sdk / "ndk/28.2.13676358/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-readelf"
    zipalign = sdk / "build-tools/36.0.0/zipalign"
    apks = args.app / "build/app/outputs/flutter-apk"
    forbidden = re.compile(r"\b(openpty|forkpty|fork|vfork|posix_spawn|execve)(@|\s|$)")

    for abi in ("arm64-v8a", "x86_64"):
        apk = apks / f"app-{abi}-debug.apk"
        with apk.open("rb") as source:
            print(apk.name, "sha256", hashlib.file_digest(source, "sha256").hexdigest())
        subprocess.run([str(zipalign), "-c", "-P", "16", "4", str(apk)], check=True)
        bridge_seen = False
        with zipfile.ZipFile(apk) as archive, tempfile.TemporaryDirectory() as scratch:
            for name in archive.namelist():
                if not (name.startswith(f"lib/{abi}/") and name.endswith(".so")):
                    continue
                library = Path(scratch) / Path(name).name
                library.write_bytes(archive.read(name))
                headers = subprocess.run(
                    [str(readelf), "--program-headers", str(library)],
                    check=True, capture_output=True, text=True,
                ).stdout
                loads = [line.split() for line in headers.splitlines() if line.strip().startswith("LOAD ")]
                if not loads or any(int(line[-1], 16) < 16384 for line in loads):
                    raise ValueError(f"{name}: invalid 16 KiB ELF alignment")
                if library.name == args.library:
                    bridge_seen = True
                    symbols = subprocess.run(
                        [str(readelf), "--dyn-syms", str(library)],
                        check=True, capture_output=True, text=True,
                    ).stdout
                    if any(" UND " in line and forbidden.search(line) for line in symbols.splitlines()):
                        raise ValueError(f"{name}: PTY/process-spawn dynamic import")
                print(name, "ELF alignments", ", ".join(line[-1] for line in loads))
        if not bridge_seen:
            raise ValueError(f"{apk}: native Scribe bridge is missing")
        print("APK/ELF alignment and bridge import checks passed")


if __name__ == "__main__":
    main()
