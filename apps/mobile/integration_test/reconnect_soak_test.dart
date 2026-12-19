import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:scribe_mobile/main.dart';
import 'package:scribe_mobile/src/rust/frb_generated.dart';

import 'support.dart';

/// Reconnects SOAK times over real TLS, taking control and sending exactly one
/// marker command per connection. The host fixture counts the bytes that
/// reached the PTY; the driver samples process memory across the run.
void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    await RustLib.init();
    await settleSimulator();
  });

  testWidgets('repeated reconnects stay bounded and never duplicate input', (
    tester,
  ) async {
    const port = String.fromEnvironment('TEST_PORT');
    const fingerprint = String.fromEnvironment('TEST_FINGERPRINT');
    const session = String.fromEnvironment('TEST_SESSION');
    const iterations = int.fromEnvironment('SOAK', defaultValue: 0);
    expect(iterations, greaterThan(0));
    await tester.pumpWidget(const ScribeApp());
    for (var index = 0; index < iterations; index++) {
      if (index == 0) {
        await addFixtureHost(tester, port, fingerprint);
      } else {
        await tapVisible(tester, find.textContaining('$testHost:$port'));
      }
      await openAndControl(tester, session);
      // One marker per connection, sent through the compose sheet because a
      // profile build cannot inject keyboard text.
      await tapVisible(tester, key('more-keys'));
      await waitFor(tester, key('compose'));
      await tapVisible(tester, key('compose'));
      await waitFor(tester, key('compose-input'));
      await setField(tester, key('compose-input'), 'r$index');
      await tapVisible(tester, key('compose-send'));
      await waitFor(tester, key('toggle-keyboard').hitTestable());
      await releaseControl(tester);
      // Going back detaches and leaves without a further connection.
      await backToComputers(tester);
    }
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
  });
}
