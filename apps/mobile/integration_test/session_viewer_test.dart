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
import 'package:scribe_mobile/window_map.dart';
import 'package:scribe_mobile/windows_screen.dart';

import 'support.dart';

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    await RustLib.init();
    await settleSimulator();
  });

  testWidgets(
    'verify host, observe, explicitly control and release one session',
    (tester) async {
      const port = String.fromEnvironment('TEST_PORT');
      const fingerprint = String.fromEnvironment('TEST_FINGERPRINT');
      const session = String.fromEnvironment('TEST_SESSION');
      expect(port, isNotEmpty);
      expect(fingerprint.length, 64);
      expect(session, isNotEmpty);
      // A stub keyboard: the test plays the part of the on-screen one.
      tester.testTextInput.register();
      addTearDown(tester.testTextInput.unregister);
      await tester.pumpWidget(const ScribeApp());
      await addFixtureHost(tester, port, fingerprint);
      // The computer's one window lists both of its workspaces, and the one
      // showing is drawn with its session's screen loaded.
      await waitFor(tester, find.byType(WorkspaceEntry));
      expect(find.byType(WorkspaceEntry), findsNWidgets(2));
      await waitFor(
        tester,
        find.byWidgetPredicate(
          (widget) => widget is WorkspaceMap && widget.previews.isNotEmpty,
        ),
      );
      await openSession(tester, session);
      await waitFor(tester, find.text('Viewing'));
      await waitFor(tester, find.byType(SessionViewport));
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
              widget is FilledButton &&
              widget.key == const ValueKey('session-control') &&
              widget.onPressed != null,
        ),
      );
      await tapVisible(tester, find.text('Take control'));
      await waitFor(tester, key('you-control'));
      // Control state is announced, not only painted.
      final semantics = tester.ensureSemantics();
      expect(
        tester.getSemantics(key('you-control')),
        isSemantics(label: 'You control this session', isLiveRegion: true),
      );
      // Taking control raises the keyboard, wired straight to the session.
      expect(tester.testTextInput.isVisible, isTrue);
      final padding = tester.testTextInput.editingState!['text'] as String;
      void keyboard(String typed, {int composing = 0}) {
        final text = '$padding$typed';
        tester.testTextInput.updateEditingValue(
          TextEditingValue(
            text: text,
            selection: TextSelection.collapsed(offset: text.length),
            composing: composing == 0
                ? TextRange.empty
                : TextRange(start: text.length - composing, end: text.length),
          ),
        );
      }

      // Text still being composed is not sent; committing it is.
      keyboard('phone', composing: 5);
      await tester.pump();
      keyboard('phone');
      await tester.testTextInput.receiveAction(TextInputAction.newline);
      await tester.pump();
      // Ctrl+C is one tap away in the sheet of extra keys.
      await tapVisible(tester, key('more-keys'));
      await waitFor(tester, find.text('^C'));
      await tapVisible(tester, find.text('^C'));
      // A tap outside the sheet closes it.
      await tester.tapAt(const Offset(200, 60));
      await tester.pumpAndSettle();
      // A latched Ctrl turns the next typed character into one chord.
      await tapVisible(tester, key('modifier-ctrl'));
      await tester.pump();
      expect(
        tester.getSemantics(key('modifier-ctrl')),
        isSemantics(
          label: 'Control modifier for the next key',
          isButton: true,
          hasToggledState: true,
          isToggled: true,
          hasTapAction: true,
        ),
      );
      semantics.dispose();
      keyboard('phoned');
      await tester.pump();
      // Hardware keys type straight into the session.
      await tester.sendKeyEvent(LogicalKeyboardKey.keyA, character: 'a');
      await tester.sendKeyEvent(LogicalKeyboardKey.keyB, character: 'b');
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowUp);
      // A paste reads the clipboard on tap and is sent only once confirmed,
      // behind the key strokes already queued.
      await Clipboard.setData(const ClipboardData(text: 'one\ntwo'));
      await tapVisible(tester, key('more-keys'));
      await waitFor(tester, key('paste'));
      await tapVisible(tester, key('paste'));
      await waitFor(tester, find.text('Paste into this session?'));
      await tapVisible(tester, key('confirm-paste'));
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
      expect(tester.takeException(), isNull);
      expect(
        tester
            .widget<SessionViewport>(find.byType(SessionViewport))
            .frame
            .columns,
        80,
      );
      await tester.binding.setSurfaceSize(null);
      await tester.pumpAndSettle();
      // Only an explicit resize changes the host, and only for the controlled
      // session; releasing control hands the desktop size back.
      await tapVisible(tester, key('session-menu'));
      await waitFor(tester, key('fit-to-phone'));
      await tapVisible(tester, key('fit-to-phone'));
      await waitFor(
        tester,
        find.byWidgetPredicate(
          (widget) =>
              widget is SessionViewport &&
              // Narrower on a phone, wider on an iPad.
              widget.frame.columns != 80 &&
              widget.frame.columns >= 20,
        ),
      );
      await releaseControl(tester);
      await waitFor(
        tester,
        find.byWidgetPredicate(
          (widget) => widget is SessionViewport && widget.frame.columns == 80,
        ),
      );
      expect(key('modifier-ctrl'), findsNothing);
      expect(tester.testTextInput.isVisible, isFalse);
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
