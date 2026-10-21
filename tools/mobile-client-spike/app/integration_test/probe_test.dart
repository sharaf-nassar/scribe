import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:scribe_mobile_spike/main.dart';
import 'package:scribe_mobile_spike/src/rust/frb_generated.dart';
import 'package:scribe_mobile_spike/terminal_view.dart';

Future<void> waitFor(WidgetTester tester, Finder finder) async {
  final deadline = DateTime.now().add(const Duration(seconds: 15));
  while (finder.evaluate().isEmpty) {
    if (DateTime.now().isAfter(deadline)) fail('Timed out waiting for $finder');
    await tester.pump(const Duration(milliseconds: 100));
  }
}

Future<void> tapVisible(WidgetTester tester, Finder finder) async {
  final deadline = DateTime.now().add(const Duration(seconds: 5));
  // Native IME resize can create new scroll extent after the first reveal.
  // Re-reveal against that extent; never send a tap to a clipped control.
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

String transcript(WidgetTester tester) => tester
    .widget<Semantics>(find.byKey(const ValueKey('terminal-transcript')))
    .properties
    .label!;

Future<void> expectWideGlyphInk(WidgetTester tester) async {
  final frame = tester
      .widget<TerminalViewport>(find.byType(TerminalViewport))
      .frame;
  final index = frame.text.indexOf('\u754c');
  expect(index, greaterThanOrEqualTo(0));
  expect(frame.wideSpacers[index + 1], isTrue);
  final boundary = tester.renderObject<RenderRepaintBoundary>(
    find.byKey(const ValueKey('terminal-pixels')),
  );
  final image = await boundary.toImage();
  final pixels = (await image.toByteData(format: ui.ImageByteFormat.rawRgba))!;
  final cellWidth = boundary.size.width / frame.cols;
  final cellHeight = boundary.size.height / frame.rows;
  final column = index % frame.cols;
  final row = index ~/ frame.cols;
  var ink = 0;
  for (
    var y = (row * cellHeight).ceil() + 1;
    y < ((row + 1) * cellHeight).floor() - 1;
    y++
  ) {
    for (
      var x = ((column + 1) * cellWidth).ceil() + 1;
      x < ((column + 2) * cellWidth).floor() - 1;
      x++
    ) {
      if (pixels.getUint8((y * image.width + x) * 4) > 50) ink++;
    }
  }
  image.dispose();
  expect(
    ink,
    greaterThan(0),
    reason: 'Wide glyph right half must survive spacer backgrounds',
  );
}

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async => RustLib.init());

  testWidgets(
    'native parser receives committed Unicode once and reports replay gaps',
    (tester) async {
      await tester.pumpWidget(const ProbeApp());
      await waitFor(tester, find.text('Local fixture. No host connected.'));
      expect(transcript(tester), contains('Scribe mobile core'));
      expect(transcript(tester), contains('e\u0301'));
      await expectWideGlyphInk(tester);

      final input = find.byKey(const ValueKey('ime-input'));
      const message = 'IME: e\u0301 \u754c';
      await tester.showKeyboard(input);
      tester.testTextInput.updateEditingValue(
        TextEditingValue(
          text: message,
          selection: TextSelection.collapsed(offset: message.length),
          composing: TextRange(start: 0, end: message.length),
        ),
      );
      await tester.pump();
      await tapVisible(tester, find.byKey(const ValueKey('commit-text')));
      await tester.pump();
      expect(transcript(tester), isNot(contains(message)));
      expect(
        find.text('Finish composing text before committing.'),
        findsOneWidget,
      );

      tester.testTextInput.updateEditingValue(
        TextEditingValue(
          text: message,
          selection: TextSelection.collapsed(offset: message.length),
        ),
      );
      await tester.pump();
      await tapVisible(tester, find.byKey(const ValueKey('commit-text')));
      await waitFor(
        tester,
        find.text('Text committed once to the local parser.'),
      );
      expect(transcript(tester).split(message).length - 1, 1);
      await tapVisible(tester, find.byKey(const ValueKey('commit-text')));
      await tester.pump();
      expect(transcript(tester).split(message).length - 1, 1);

      FocusManager.instance.primaryFocus?.unfocus();
      await tester.pumpAndSettle();
      await tapVisible(tester, find.text('Check fidelity'));
      await waitFor(
        tester,
        find.textContaining('Kitty keyboard state: NOT preserved'),
      );
      expect(
        find.textContaining('ASCII and ANSI colors: preserved'),
        findsOneWidget,
      );
      // IntegrationTest uses its own view configuration. Set the actual render
      // surface to the height remaining under a landscape software keyboard.
      addTearDown(() => tester.binding.setSurfaceSize(null));
      await tester.binding.setSurfaceSize(const Size(800, 150));
      await tester.pumpAndSettle();
      expect(tester.getSize(find.byType(Scaffold)), const Size(800, 150));
      expect(tester.takeException(), isNull);
      expect(
        tester
            .widget<TerminalViewport>(find.byType(TerminalViewport))
            .frame
            .cols,
        40,
      );
      await tester.ensureVisible(input);
      await tester.pump();
      expect(tester.takeException(), isNull);
      await tester.binding.setSurfaceSize(null);
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pump();
    },
  );
}
