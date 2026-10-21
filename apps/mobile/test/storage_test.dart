import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/src/rust/api/simple.dart';
import 'package:scribe_mobile/storage.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'saved identities and pins round-trip through the secure platform boundary',
    () async {
      Uint8List? sealedPayload;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(platform, (call) async {
            if (call.method == 'loadState') return sealedPayload;
            if (call.method == 'saveState') {
              sealedPayload = call.arguments as Uint8List;
              return null;
            }
            throw MissingPluginException();
          });
      addTearDown(
        () => TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(platform, null),
      );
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
      expect(restored.credential!.privateKey, [3, 4]);
      expect(utf8.decode(sealedPayload!), isNot(contains('terminal')));

      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(platform, (call) async {
            throw PlatformException(code: 'storage_unavailable');
          });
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
