import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/device.dart';
import 'package:scribe_mobile/src/rust/api/simple.dart';
import 'package:scribe_mobile/storage.dart';

import 'support.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'saved identities and pins round-trip through the secure platform boundary',
    () async {
      final phone = fakeDevice();
      final original = SavedState();
      original.credential = Credential(
        certificate: Uint8List.fromList([1, 2]),
        privateKey: Uint8List.fromList([3, 4]),
      );
      final pin = List.filled(64, 'a').join();
      await original.remember(
        SavedHost(
          address: 'workstation.local',
          port: 46062,
          tailnet: false,
          pin: pin,
        ),
      );
      final restored = SavedState();
      await restored.load();
      expect(restored.hosts.single.pin, pin);
      // The same computer answering at its Tailscale address is recognised
      // by its key; any other key is still a computer never seen.
      expect(restored.knows(pin), isTrue);
      expect(restored.knows(List.filled(64, 'b').join()), isFalse);
      expect(restored.credential!.privateKey, [3, 4]);
      expect(utf8.decode(phone.state!), isNot(contains('terminal')));

      phone.refusal = PlatformException(code: errorStorage);
      await expectLater(
        restored.forget(restored.hosts.single),
        throwsA(isA<PlatformException>()),
      );
      expect(
        restored.hosts.single.pin,
        pin,
        reason: 'A failed write cannot forget a trusted pin in memory',
      );
    },
  );

  test('malformed host state cannot loosen identity verification', () {
    expect(
      () => SavedHost.fromJson({
        'address': 'host',
        'port': 46062,
        'tailnet': false,
        'pin': 'bad',
      }),
      throwsFormatException,
    );
    expect(
      () => SavedHost.fromJson({'address': 'host', 'port': 0, 'tailnet': true}),
      throwsFormatException,
    );
  });
}
