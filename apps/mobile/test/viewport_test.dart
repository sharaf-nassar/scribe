import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/terminal_view.dart';

import 'support.dart';

void main() {
  setUpAll(loadFonts);

  testWidgets('touch moves the local view and never the session', (
    tester,
  ) async {
    final history = <int>[], sizes = <double>[];
    var offset = 0;
    late StateSetter rebuild;
    final frame = frameOf(
      const ['bottom line'],
      columns: 80,
      rows: 24,
      history: 100,
    );
    await tester.pumpWidget(
      MaterialApp(
        home: Center(
          child: SizedBox(
            width: 400,
            height: 300,
            child: StatefulBuilder(
              builder: (context, setState) {
                rebuild = setState;
                return SessionViewport(
                  frame: frame,
                  fontSize: 14,
                  offset: offset,
                  onHistory: (rows) => history.add(offset = rows),
                  onFontSize: sizes.add,
                );
              },
            ),
          ),
        ),
      ),
    );
    final cell = SessionViewport.cellFor(14);
    final grid = find.byKey(const ValueKey('terminal-pixels'));
    final view = tester.getRect(find.byType(SessionViewport));
    // A screen taller than the view opens on its last rows.
    expect(tester.getRect(grid).bottom, moreOrLessEquals(view.bottom));
    expect(tester.getRect(grid).left, view.left);
    // Dragging down walks up the screen first, then into the host's history.
    await tester.drag(
      grid,
      Offset(0, cell.height * 4 + 9),
      warnIfMissed: false,
    );
    await tester.pump();
    expect(history, isEmpty);
    expect(tester.getRect(grid).bottom, greaterThan(view.bottom));
    await tester.drag(
      grid,
      Offset(0, cell.height * 10 + 9),
      warnIfMissed: false,
    );
    await tester.pump();
    expect(history.last, greaterThan(0));
    expect(find.byKey(const ValueKey('to-live')), findsOneWidget);
    // Dragging sideways pans a wide screen and asks the host for nothing.
    final asked = history.length;
    await tester.drag(grid, const Offset(-120, 0), warnIfMissed: false);
    await tester.pump();
    expect(tester.getRect(grid).left, lessThan(view.left - 100));
    expect(history.length, asked);
    // "Live" returns to the newest output.
    await tester.tap(find.byKey(const ValueKey('to-live')));
    rebuild(() {});
    await tester.pump();
    expect(history.last, 0);
    expect(find.byKey(const ValueKey('to-live')), findsNothing);
    // A clumsy two-finger touch is not a zoom; a real pinch is.
    Future<void> pinch(double apart) async {
      final one = await tester.startGesture(view.center - const Offset(40, 0));
      final two = await tester.startGesture(view.center + const Offset(40, 0));
      await one.moveBy(Offset(-apart, 0));
      await two.moveBy(Offset(apart, 0));
      await tester.pump();
      await one.up();
      await two.up();
      await tester.pump();
    }

    await pinch(1);
    expect(sizes, isEmpty);
    await pinch(30);
    expect(sizes.last, greaterThan(14));
  });

  testWidgets(
    'fullscreen wheel follows the painted cell only with permission',
    (tester) async {
      final events = <(int, int, bool)>[];
      final history = <int>[];
      Future<void> show({required bool typing, required bool wheel}) =>
          tester.pumpWidget(
            MaterialApp(
              home: Center(
                child: SizedBox(
                  width: 320,
                  height: 300,
                  child: SessionViewport(
                    frame: frameOf(
                      const ['Pi'],
                      columns: 80,
                      rows: 36,
                      wheel: wheel,
                    ),
                    fontSize: 14,
                    controlling: typing,
                    onHistory: history.add,
                    onWheel: (x, y, up) => events.add((x, y, up)),
                  ),
                ),
              ),
            ),
          );
      await show(typing: true, wheel: true);
      final view = find.byType(SessionViewport);
      await tester.drag(view, const Offset(-90, 0));
      await tester.pumpAndSettle();
      expect(events, isEmpty);
      final cell = SessionViewport.cellFor(14);
      final grid = tester.getRect(
        find.byKey(const ValueKey('terminal-pixels')),
      );
      final center = tester.getCenter(view);
      for (final dy in [90.0, -90.0]) {
        await tester.dragFrom(center, Offset(0, dy));
        await tester.pumpAndSettle();
        expect(events.last, (
          ((center.dx - grid.left) / cell.width).floor(),
          ((center.dy + dy - grid.top) / cell.height).floor(),
          dy > 0,
        ));
      }
      expect(history, isEmpty);
      events.clear();
      await show(typing: false, wheel: true);
      await tester.drag(view, const Offset(0, 90));
      await show(typing: true, wheel: false);
      await tester.drag(view, const Offset(0, 90));
      expect(events, isEmpty);
    },
  );

  test('fit-width picks the largest size that shows every column', () {
    final size = SessionViewport.fitFontSize(132, 400);
    expect(SessionViewport.cellFor(size).width * 132, lessThanOrEqualTo(400));
    expect(SessionViewport.cellFor(size + .2).width * 132, greaterThan(400));
  });
}
