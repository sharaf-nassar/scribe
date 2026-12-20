#!/usr/bin/env python3
"""Run the viewer against a loopback-only server fixture on a dedicated emulator.

`--simulator UDID` runs it on a booted iPhone simulator instead, on a Mac. A
simulator shares its Mac's loopback, so it reaches the fixture directly.

`--soak N` runs the reconnect soak instead: N real TLS reconnects, one marker
command each, with the fixture counting PTY bytes and this driver sampling the
app's PSS to reject monotonic growth. `--share`, with `--soak` or `--latency`,
sets the fixture host to share its sessions, so those flows type without
taking control; the viewer test is about taking control and has no such run.

`--tailscale ADDRESS` binds the fixture to this machine's Tailscale address and
has the app add it as a computer reached over Tailscale, so a phone on mobile
data with Tailscale up runs the same flows over the real tailnet.

On Android the app under test is its own package: debug and profile builds
install as `dev.scribe.scribe_mobile.test`, beside the app a person uses, and
only that package's state is cleared.
"""

import argparse
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import threading
import time

# The debug and profile builds this driver installs, never the released app.
PACKAGE = "dev.scribe.scribe_mobile.test"
BUNDLE = "com.scribeterminal.mobile"


def adb(device, *args, timeout=15):
    return subprocess.run(["adb", "-s", device, *args], capture_output=True, text=True,
                          timeout=timeout)


def total_pss_kb(out):
    match = re.search(r"TOTAL PSS:\s+(\d+)", out) or re.search(r"^\s*TOTAL\s+(\d+)", out, re.M)
    return int(match.group(1)) if match else None


def sample_pss(device, samples, stop, breakdown):
    while not stop.wait(2.0):
        out = adb(device, "shell", "dumpsys", "meminfo", PACKAGE).stdout
        value = total_pss_kb(out)
        if value is not None:
            samples.append(value)
            # Keep the latest per-category summary to explain the total.
            breakdown[:] = [out[out.find("App Summary"):out.find("Objects")].strip()]


def check_pss(samples):
    """Late samples must not outgrow the warmed-up middle: no monotonic growth."""
    if len(samples) < 9:
        raise RuntimeError(f"too few PSS samples to judge growth: {samples}")
    third = len(samples) // 3
    warm = max(samples[third:2 * third])
    late = max(samples[2 * third:])
    limit = int(warm * 1.25) + 16 * 1024
    print(f"PSS kB: first={samples[0]} warm-max={warm} late-max={late} limit={limit} n={len(samples)}")
    print("PSS series kB:", samples[::max(1, len(samples) // 16)])
    if late > limit:
        raise RuntimeError(f"app PSS kept growing across reconnects: late {late} kB > {limit} kB")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", default="emulator-5554")
    parser.add_argument("--soak", type=int, default=0, help="reconnect iterations; 0 runs the viewer test")
    parser.add_argument("--latency", action="store_true",
                        help="measure key echo latency, frame times and reconnect recovery")
    parser.add_argument("--share", action="store_true",
                        help="the host shares its sessions: typing without taking control")
    parser.add_argument("--lan", metavar="ADDRESS",
                        help="bind the fixture to this LAN address so the phone connects over Wi-Fi")
    parser.add_argument("--tailscale", metavar="ADDRESS",
                        help="bind the fixture to this Tailscale address; the phone adds it as "
                             "a computer reached over Tailscale")
    parser.add_argument("--profile", action="store_true",
                        help="run a profile build through flutter drive, for memory figures")
    parser.add_argument("--physical", action="store_true",
                        help="allow a USB device; the test build's own state is cleared")
    parser.add_argument("--simulator", metavar="UDID",
                        help="run on this booted iPhone simulator; its copy of the app is removed")
    args = parser.parse_args()
    ios = args.simulator is not None
    if ios:
        if args.soak or args.profile or args.physical or args.lan or args.tailscale:
            parser.error("--simulator runs the viewer and latency tests only")
        args.device = args.simulator
    if args.share and not (args.soak or args.latency):
        parser.error("--share needs --soak or --latency: the viewer test is about taking control")
    if args.lan and args.tailscale:
        parser.error("--lan and --tailscale each name the one address the fixture binds")
    # Either names the address the phone dials instead of an adb tunnel.
    direct = args.lan or args.tailscale
    physical = not ios and not args.device.startswith("emulator-")
    if physical and not args.physical:
        parser.error("this driver resets its test app; pass --physical to allow a real device")
    root = Path(__file__).resolve().parents[2]
    output = root / "test-output"
    output.mkdir(exist_ok=True)
    metadata = output / "mobile-device-peer.json"
    metadata.unlink(missing_ok=True)
    log = output / "mobile-device-peer.log"
    if ios:
        # Removing the app is what makes its next launch forget saved state.
        subprocess.run(["xcrun", "simctl", "uninstall", args.device, BUNDLE], check=False)
    else:
        # ADB availability precedes Android package-manager readiness.
        boot_deadline = time.monotonic() + 120
        while adb(args.device, "shell", "getprop", "sys.boot_completed", timeout=10).stdout.strip() != "1":
            if time.monotonic() >= boot_deadline:
                raise TimeoutError("Android did not finish booting")
            time.sleep(0.25)
        adb(args.device, "shell", "pm", "clear", PACKAGE)
    env = dict(os.environ)
    if args.soak:
        env["SCRIBE_MOBILE_SOAK"] = str(args.soak)
    elif args.latency:
        env["SCRIBE_MOBILE_ECHO"] = "1"
    if direct:
        env["SCRIBE_MOBILE_BIND"] = direct
    if args.share:
        env["SCRIBE_MOBILE_SHARE"] = "1"
    if ios:
        # The simulator's app is built once the fixture's address is known.
        env["SCRIBE_MOBILE_WAIT_MINUTES"] = "20"
    with log.open("w") as server_log:
        server = subprocess.Popen([
            "cargo", "test", "-p", "scribe-server", "--lib", "mobile_device_fixture",
            "--jobs", "4", "--", "--ignored",
        ], cwd=root, stdout=server_log, stderr=subprocess.STDOUT, start_new_session=True, env=env)
        samples, breakdown, stop = [], [], threading.Event()
        sampler = None
        try:
            deadline = time.monotonic() + 180
            while not metadata.exists():
                if server.poll() is not None:
                    raise RuntimeError(f"Server fixture exited; see {log}")
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"Server fixture did not start; see {log}")
                time.sleep(0.1)
            fixture = json.loads(metadata.read_text())
            tunnel = f"tcp:{fixture['port']}"
            host = []
            if direct:
                host = [f"--dart-define=TEST_HOST={direct}"]
                if args.tailscale:
                    host.append("--dart-define=TEST_TAILSCALE=true")
            elif ios:
                host = ["--dart-define=TEST_HOST=127.0.0.1"]
            elif physical:
                # A phone reaches the loopback fixture through an adb reverse tunnel.
                if adb(args.device, "reverse", tunnel, tunnel).returncode != 0:
                    raise RuntimeError("adb reverse failed; is the device authorized?")
                host = ["--dart-define=TEST_HOST=127.0.0.1"]
            if args.soak:
                script, timeout, extra = ("integration_test/reconnect_soak_test.dart",
                                          f"{args.soak * 15 + 60}s", [f"--dart-define=SOAK={args.soak}"])
                sampler = threading.Thread(target=sample_pss, args=(args.device, samples, stop, breakdown),
                                           daemon=True)
                sampler.start()
            elif args.latency:
                script, timeout, extra = "integration_test/latency_test.dart", "240s", []
            else:
                script, timeout, extra = "integration_test/session_viewer_test.dart", "90s", []
            # `flutter test` only builds debug; a profile build needs the driver entry.
            # Both tools uninstall the app when they finish unless told not to,
            # and an uninstall takes its home-screen icon with it.
            # `flutter test` cannot find the app's VM on a simulator in CI; the
            # script starts the app itself and attaches to it.
            runner = ["ios/simulator-test.sh", args.device, script] if ios else [
                "flutter", "drive", "--profile", "--keep-app-running",
                "--driver=test_driver/integration_test.dart",
                f"--target={script}", "-d", args.device] if args.profile else [
                "flutter", "-v", "test", script, "-d", args.device, "--reporter", "expanded",
                "--no-uninstall", "--timeout", timeout]
            subprocess.run([
                *runner,
                f"--dart-define=TEST_PORT={fixture['port']}",
                f"--dart-define=TEST_FINGERPRINT={fixture['fingerprint']}",
                f"--dart-define=TEST_SESSION={fixture['session_id']}",
                *host,
                *extra,
                *(["--dart-define=SHARED=true"] if args.share else []),
            ], cwd=root / "apps/mobile", check=True,
                timeout=1500 if ios else args.soak * 15 + 300)
            if server.wait(timeout=30) != 0:
                raise RuntimeError(f"Server-side invariants failed; see {log}")
        finally:
            if ios:
                subprocess.run(["xcrun", "simctl", "terminate", args.device, BUNDLE], check=False)
            else:
                adb(args.device, "shell", "am", "force-stop", PACKAGE)
            if physical and not direct and metadata.exists():
                port = json.loads(metadata.read_text())["port"]
                adb(args.device, "reverse", "--remove", f"tcp:{port}")
            stop.set()
            if sampler is not None:
                sampler.join(timeout=5)
            if server.poll() is None:
                os.killpg(server.pid, signal.SIGTERM)
                try:
                    server.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(server.pid, signal.SIGKILL)
                    server.wait(timeout=5)
            metadata.unlink(missing_ok=True)
    if args.soak:
        check_pss(samples)
        print(*breakdown)
        print(f"Reconnect soak passed: {args.soak} connections, one marker each, PTY bytes matched.")
    else:
        print("Mobile UI and authenticated server fixture passed; host PTYs were preserved.")


if __name__ == "__main__":
    main()
