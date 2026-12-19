#!/usr/bin/env bash
# Run one integration test on a booted iPhone simulator.
#
#   ios/simulator-test.sh <simulator udid> <integration_test/x_test.dart> [build flags]
#
# `flutter test -d <simulator>` learns where the app's Dart VM is by reading
# the simulator's log, and on GitHub's Macs it never hears: the app starts,
# says where its VM is, and the tool waits until the job is cancelled. So
# this builds and starts the app itself, on a port chosen here, and has
# `flutter drive` attach to it and collect the results.
set -euo pipefail

SIMULATOR="${1:?simulator udid}"
TARGET="${2:?integration test to run}"
shift 2

BUNDLE="com.scribeterminal.mobile"
PORT="${SCRIBE_VM_SERVICE_PORT:-48111}"

cd "$(dirname "${BASH_SOURCE[0]}")/.."

flutter build ios --simulator --debug --target "$TARGET" "$@"
xcrun simctl terminate "$SIMULATOR" "$BUNDLE" > /dev/null 2>&1 || true
xcrun simctl install "$SIMULATOR" build/ios/iphonesimulator/Runner.app
xcrun simctl launch "$SIMULATOR" "$BUNDLE" \
    --vm-service-port="$PORT" --disable-service-auth-codes

# The tests begin as the app starts; the driver asks for their results.
for _ in $(seq 1 60); do
    if nc -z 127.0.0.1 "$PORT" 2> /dev/null; then
        break
    fi
    sleep 1
done
nc -z 127.0.0.1 "$PORT" || {
    echo "error: the app did not open its Dart VM on port ${PORT}" >&2
    exit 1
}

flutter drive -d "$SIMULATOR" --no-pub \
    --use-existing-app="http://127.0.0.1:${PORT}/" \
    --driver=test_driver/integration_test.dart
