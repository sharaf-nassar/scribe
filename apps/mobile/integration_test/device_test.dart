import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:scribe_mobile/connection.dart';
import 'package:scribe_mobile/device.dart';

import 'support.dart';

/// A service the machine running the test advertises as `_scribe._tcp`, when
/// it does: the search must then find it and resolve it to an address.
const advertised = String.fromEnvironment('ADVERTISED');

/// A phone that never answers must fail its test by name: tests on a device
/// have no time limit of their own.
const _patience = Timeout(Duration(minutes: 2));

/// The one place Android's and iPhone's answers to pigeons/device.dart are
/// held to the same behaviour: this file runs unchanged on both.
void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(settleSimulator);

  testWidgets('saved state comes back as it was written', (tester) async {
    final before = await device.loadState();
    addTearDown(() async {
      if (before != null) await device.saveState(before);
    });
    // The most the contract allows, so the store's own limit is met too.
    final state = Uint8List.fromList(
      List.generate(maxStateBytes, (index) => index * 31 % 251),
    );
    await device.saveState(state);
    expect(await device.loadState(), state);
    await device.saveState(Uint8List.fromList([7]));
    expect(await device.loadState(), [7], reason: 'a save replaces the last');
  }, timeout: _patience);

  testWidgets('more than the limit is refused and nothing is lost', (
    tester,
  ) async {
    final before = await device.loadState();
    addTearDown(() async {
      if (before != null) await device.saveState(before);
    });
    await device.saveState(Uint8List.fromList([1, 2, 3]));
    await expectLater(
      device.saveState(Uint8List(maxStateBytes + 1)),
      throwsA(
        isA<PlatformException>().having(
          (failure) => failure.code,
          'code',
          errorInvalidState,
        ),
      ),
    );
    expect(await device.loadState(), [1, 2, 3]);
  }, timeout: _patience);

  testWidgets(
    'the phone names itself and its version and answers about a VPN',
    (tester) async {
      final version = await device.appVersion();
      expect(version.name, matches(RegExp(r'^\d+\.\d+\.\d+')));
      expect(version.code, greaterThan(0));
      expect((await device.deviceName()).trim(), isNotEmpty);
      // Either answer is right; it must answer.
      await device.vpnActive();
    },
    timeout: _patience,
  );

  testWidgets('a search of the network answers within its window', (
    tester,
  ) async {
    const window = Connection.discoveryWindow;
    final clock = Stopwatch()..start();
    final found = await device.discoverHosts(
      scribeService,
      window.inMilliseconds,
      Connection.maxFound,
    );
    expect(clock.elapsed, lessThan(window + const Duration(seconds: 12)));
    expect(found.length, lessThanOrEqualTo(Connection.maxFound));
    for (final host in found) {
      expect(host.address, matches(RegExp(r'^[0-9a-fA-F.:%]+$')));
      expect(host.port, inInclusiveRange(1, 65535));
    }
    if (advertised.isNotEmpty) {
      final match = found.where((host) => host.name == advertised);
      expect(match, hasLength(1), reason: 'found: ${found.map((h) => h.name)}');
      expect(match.single.port, 46062);
      expect(match.single.address, matches(RegExp(r'^\d+\.\d+\.\d+\.\d+$')));
    }
  }, timeout: _patience);
}
