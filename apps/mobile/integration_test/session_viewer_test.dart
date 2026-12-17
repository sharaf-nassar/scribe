import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:scribe_mobile/main.dart';
import 'package:scribe_mobile/src/rust/frb_generated.dart';
import 'package:scribe_mobile/storage.dart';
import 'package:scribe_mobile/terminal_view.dart';

import 'support.dart';

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async => RustLib.init());

  testWidgets(
    'verify host, observe, explicitly control and release one session',
    (tester) async {
      const port = String.fromEnvironment('TEST_PORT');
      const fingerprint = String.fromEnvironment('TEST_FINGERPRINT');
      const session = String.fromEnvironment('TEST_SESSION');
      expect(port, isNotEmpty);
      expect(fingerprint.length, 64);
      expect(session, isNotEmpty);
      await tester.pumpWidget(const ScribeApp());
      await waitFor(tester, find.text('Choose a host'));
      await tester.enterText(field('Hostname or IP address'), '10.0.2.2');
      await tester.enterText(field('Port'), port);
      FocusManager.instance.primaryFocus?.unfocus();
      await tapVisible(tester, find.text('Connect'));
      await waitFor(tester, find.text('Verify this Scribe host'));
      expect(find.text(fingerprint), findsOneWidget);
      await tapVisible(tester, find.text('Fingerprint matches'));
      await waitFor(tester, find.byKey(ValueKey('session-$session')));
      await tapVisible(tester, find.byKey(ValueKey('session-$session')));
      await waitFor(tester, find.text('Viewing only'));
      final viewport = tester.widget<SessionViewport>(
        find.byType(SessionViewport),
      );
      expect(viewport.transcript, contains('Scribe mobile live fixture'));
      expect(viewport.frame.columns, 80);
      expect(viewport.frame.rows, 24);
      // A green classic image and a blue placeholder image from the host
      // reach real painted pixels: one classic entry plus two placeholder cells.
      await waitFor(
        tester,
        find.byWidgetPredicate(
          (widget) =>
              widget is SessionViewport &&
              widget.images != null &&
              widget.frame.scene?.placements.length == 3,
        ),
      );
      await tester.pump();
      final painted = tester.widget<SessionViewport>(
        find.byType(SessionViewport),
      );
      final placement = painted.frame.scene!.placements.singleWhere(
        (item) => item.widthCells == 4,
      );
      expect(placement.heightCells, 2);
      final placeholderCells = painted.frame.scene!.placements
          .where((item) => item.widthCells == 2)
          .toList();
      expect(placeholderCells, hasLength(2));
      expect(placeholderCells.first.clipWidthCells, 1);
      expect(painted.frame.scene!.overBudget, isFalse);
      final boundary = tester.renderObject<RenderRepaintBoundary>(
        find.byKey(const ValueKey('terminal-pixels')),
      );
      final image = await boundary.toImage();
      final pixels = (await image.toByteData(
        format: ui.ImageByteFormat.rawRgba,
      ))!;
      final cellWidth = boundary.size.width / painted.frame.columns;
      final cellHeight = boundary.size.height / painted.frame.rows;
      final x = ((placement.leftCells + 2) * cellWidth).round();
      final y = ((placement.topCells + 1) * cellHeight).round();
      final offset = (y * image.width + x) * 4;
      expect(pixels.getUint8(offset), lessThan(40), reason: 'red');
      expect(pixels.getUint8(offset + 1), greaterThan(200), reason: 'green');
      expect(pixels.getUint8(offset + 2), lessThan(40), reason: 'blue');
      final cell = placeholderCells.first;
      final cellX = ((cell.clipLeftCells + 0.5) * cellWidth).round();
      final cellY = ((cell.clipTopCells + 0.5) * cellHeight).round();
      final cellOffset = (cellY * image.width + cellX) * 4;
      expect(
        pixels.getUint8(cellOffset),
        lessThan(40),
        reason: 'placeholder red',
      );
      expect(
        pixels.getUint8(cellOffset + 1),
        lessThan(40),
        reason: 'placeholder green',
      );
      expect(
        pixels.getUint8(cellOffset + 2),
        greaterThan(200),
        reason: 'placeholder blue',
      );
      image.dispose();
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
      // Control state is announced, not only painted.
      final semantics = tester.ensureSemantics();
      expect(
        tester.getSemantics(find.text('You control this session')),
        isSemantics(isLiveRegion: true),
      );
      final input = find.byKey(const ValueKey('terminal-input'));
      await tester.showKeyboard(input);
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: 'phone',
          selection: TextSelection.collapsed(offset: 5),
          composing: TextRange(start: 0, end: 5),
        ),
      );
      await tester.pump();
      await tapVisible(tester, find.byKey(const ValueKey('send-text')));
      await waitFor(tester, find.text('Finish composing text before sending.'));
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: 'phone',
          selection: TextSelection.collapsed(offset: 5),
        ),
      );
      await tester.pump();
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
      await tapVisible(tester, find.text('Ctrl+C'));
      // A latched Ctrl turns the next typed character into one chord.
      await tapVisible(tester, find.byKey(const ValueKey('modifier-Ctrl')));
      await tester.pump();
      expect(
        tester.getSemantics(find.byKey(const ValueKey('modifier-Ctrl'))),
        isSemantics(
          label: 'Control modifier for the next key',
          isButton: true,
          isToggled: true,
        ),
      );
      semantics.dispose();
      await tester.showKeyboard(input);
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: 'd',
          selection: TextSelection.collapsed(offset: 1),
        ),
      );
      await tester.pump();
      expect(tester.widget<TextField>(input).controller!.text, isEmpty);
      // Hardware keys type straight into the session while the draft is empty.
      await tester.sendKeyEvent(LogicalKeyboardKey.keyA, character: 'a');
      await tester.sendKeyEvent(LogicalKeyboardKey.keyB, character: 'b');
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowUp);
      // A paste reads the clipboard on tap and is sent only once confirmed,
      // behind the key strokes already queued.
      await Clipboard.setData(const ClipboardData(text: 'one\ntwo'));
      await tapVisible(tester, find.byKey(const ValueKey('paste')));
      await waitFor(tester, find.text('Paste into this session?'));
      await tapVisible(tester, find.byKey(const ValueKey('confirm-paste')));
      await waitFor(
        tester,
        find.byWidgetPredicate(
          (widget) =>
              widget is SessionViewport &&
              widget.transcript.contains('Mobile input accepted'),
        ),
      );
      // Phone layout and IME changes never send a PTY resize.
      addTearDown(() => tester.binding.setSurfaceSize(null));
      await tester.binding.setSurfaceSize(const Size(800, 150));
      await tester.pumpAndSettle();
      await tester.ensureVisible(input);
      await tester.pump();
      expect(tester.takeException(), isNull);
      expect(
        tester
            .widget<SessionViewport>(find.byType(SessionViewport))
            .frame
            .columns,
        80,
      );
      await tester.binding.setSurfaceSize(null);
      FocusManager.instance.primaryFocus?.unfocus();
      // Only an explicit fit resizes the host, and only for the controlled
      // session; releasing control hands the desktop size back.
      await tapVisible(tester, find.byKey(const ValueKey('fit-to-phone')));
      await waitFor(
        tester,
        find.byWidgetPredicate(
          (widget) =>
              widget is SessionViewport &&
              widget.frame.columns < 80 &&
              widget.frame.columns >= 20,
        ),
      );
      await tapVisible(tester, find.text('Release control'));
      await waitFor(tester, find.text('Viewing only'));
      await waitFor(
        tester,
        find.byWidgetPredicate(
          (widget) => widget is SessionViewport && widget.frame.columns == 80,
        ),
      );
      expect(input, findsNothing);
      // This reads the actual Android encrypted state, not a platform mock.
      final saved = SavedState();
      await saved.load();
      expect(saved.hosts.single.pin, fingerprint);
      expect(saved.credential, isNotNull);
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pump();
    },
  );
}
