import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/connection.dart';
import 'package:scribe_mobile/device.dart';

import 'support.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('every refusal the phone can answer with has its own words', () {
    final said = {
      for (final code in [
        errorLocked,
        errorStorage,
        errorInvalidState,
        errorDiscovery,
        errorDiscoveryDenied,
      ])
        code: deviceProblem(PlatformException(code: code)),
    };
    expect(said.values.toSet(), hasLength(said.length));
    // An unknown refusal still says something, and a message it carries
    // is passed on.
    expect(deviceProblem(PlatformException(code: 'novel')), isNotEmpty);
    expect(
      deviceProblem(PlatformException(code: 'vpn', message: 'Turn it on.')),
      'Turn it on.',
    );
  });

  testWidgets('an iPad is not called a phone', (tester) async {
    addTearDown(tester.view.reset);
    addTearDown(() => debugDefaultTargetPlatformOverride = null);
    tester.view.devicePixelRatio = 2;
    tester.view.physicalSize = const Size(402, 874) * 2;
    expect(thisDevice, 'this phone');
    // On its side a phone is still narrower than any iPad.
    tester.view.physicalSize = const Size(874, 402) * 2;
    expect(thisDevice, 'this phone');
    tester.view.physicalSize = const Size(1024, 1366) * 2;
    expect(thisDevice, 'this tablet');
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    expect(thisDevice, 'this iPad');
    debugDefaultTargetPlatformOverride = null;
  });

  test('a search asks the phone for the service, window and limit', () async {
    final phone = fakeDevice()
      ..hosts = [
        for (var index = 0; index < 40; index++)
          HostAdvert(name: 'pc$index', address: '10.0.0.$index', port: 46062),
        HostAdvert(name: 'no-port', address: '10.0.1.1', port: 0),
      ];
    final link = Connection();
    addTearDown(link.dispose);
    await link.discover();
    expect(phone.searched, (scribeService, 3000, 32));
    // A phone that answers with more than was asked for is not believed.
    expect(link.found, hasLength(32));
  });

  test('a refused search says why in the app\'s own words', () async {
    fakeDevice().searchRefusal = PlatformException(code: errorDiscoveryDenied);
    final link = Connection();
    addTearDown(link.dispose);
    await link.discover();
    expect(link.error, contains('local network'));
    expect(link.searching, isFalse);
  });

  test('the phone browses for the service computers advertise', () {
    // The computer's side, with the domain the phone's browser adds itself.
    final server = File('../../crates/scribe-server/src/lan/discovery.rs')
        .readAsStringSync();
    expect(server, contains('SERVICE_TYPE: &str = "$scribeService.local."'));
    // An iPhone may only browse for services its Info.plist declares.
    final plist = File('ios/Runner/Info.plist').readAsStringSync();
    expect(
      plist,
      matches(
        RegExp(
          '<key>NSBonjourServices</key>\\s*<array>\\s*'
          '<string>$scribeService</string>',
        ),
      ),
    );
  });
}
