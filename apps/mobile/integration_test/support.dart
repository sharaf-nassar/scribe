import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

/// The fixture host: the emulator's alias for its machine unless the driver
/// tunnels a physical device to it.
const testHost = String.fromEnvironment('TEST_HOST', defaultValue: '10.0.2.2');

Future<void> waitFor(
  WidgetTester tester,
  Finder finder, {
  Duration timeout = const Duration(seconds: 20),
  Duration step = const Duration(milliseconds: 100),
}) async {
  final deadline = DateTime.now().add(timeout);
  while (finder.evaluate().isEmpty) {
    if (DateTime.now().isAfter(deadline)) {
      // The app blocks screenshots, so name what the screen showed instead.
      final shown = tester
          .widgetList<Text>(find.byType(Text))
          .map((text) => text.data)
          .whereType<String>()
          .join(' | ');
      fail('Timed out waiting for $finder. On screen: $shown');
    }
    await tester.pump(step);
  }
}

Future<void> tapVisible(WidgetTester tester, Finder finder) async {
  final deadline = DateTime.now().add(const Duration(seconds: 5));
  while (true) {
    await tester.ensureVisible(finder);
    await tester.pumpAndSettle();
    if (finder.hitTestable().evaluate().isNotEmpty) break;
    if (DateTime.now().isAfter(deadline)) {
      fail('Control remains clipped: $finder');
    }
  }
  await tester.tap(finder);
}

/// Sets a field through its controller. Injected IME text reaches the
/// framework only in debug builds, so the profile soak cannot use enterText.
Future<void> setField(WidgetTester tester, Finder finder, String text) async {
  tester.widget<TextField>(finder).controller!.text = text;
  await tester.pump();
}

Finder field(String label) => find.byWidgetPredicate(
  (widget) => widget is TextField && widget.decoration?.labelText == label,
);
