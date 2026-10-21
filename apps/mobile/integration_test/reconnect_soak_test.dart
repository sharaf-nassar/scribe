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
  setUpAll(() async => RustLib.init());

  testWidgets('repeated reconnects stay bounded and never duplicate input', (
    tester,
  ) async {
    const port = String.fromEnvironment('TEST_PORT');
    const fingerprint = String.fromEnvironment('TEST_FINGERPRINT');
    const session = String.fromEnvironment('TEST_SESSION');
    const iterations = int.fromEnvironment('SOAK', defaultValue: 0);
    expect(iterations, greaterThan(0));
    await tester.pumpWidget(const ScribeApp());
    await waitFor(tester, find.text('Choose a host'));
    final input = find.byKey(const ValueKey('terminal-input'));
    for (var index = 0; index < iterations; index++) {
      if (index == 0) {
        await tester.enterText(field('Hostname or IP address'), '10.0.2.2');
        await tester.enterText(field('Port'), port);
        FocusManager.instance.primaryFocus?.unfocus();
        await tapVisible(tester, find.text('Connect'));
        await waitFor(tester, find.text('Verify this Scribe host'));
        expect(find.text(fingerprint), findsOneWidget);
        await tapVisible(tester, find.text('Fingerprint matches'));
      } else {
        await tapVisible(tester, find.textContaining('10.0.2.2:$port'));
      }
      await waitFor(tester, find.byKey(ValueKey('session-$session')));
      await tapVisible(tester, find.byKey(ValueKey('session-$session')));
      await waitFor(tester, find.text('Viewing only'));
      await waitFor(
        tester,
        find.byWidgetPredicate(
          (widget) =>
              widget is TextButton &&
              widget.key == const ValueKey('session-control') &&
              widget.onPressed != null,
        ),
      );
      await tapVisible(tester, find.text('Take control'));
      await waitFor(tester, find.text('You control this session'));
      await tester.enterText(input, 'r$index');
      await tapVisible(tester, find.byKey(const ValueKey('send-text')));
      await waitFor(
        tester,
        find.byWidgetPredicate(
          (widget) =>
              widget is TextField &&
              widget.key == const ValueKey('terminal-input') &&
              widget.controller!.text.isEmpty &&
              !widget.readOnly,
        ),
      );
      await tapVisible(tester, find.text('Release control'));
      await waitFor(tester, find.text('Viewing only'));
      // Disconnect returns to the host list without a further connection.
      await tapVisible(tester, find.byTooltip('Disconnect'));
      await waitFor(tester, find.text('Choose a host'));
    }
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
  });
}
