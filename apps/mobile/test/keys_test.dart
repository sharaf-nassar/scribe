import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/keys.dart';

void main() {
  test('hardware keys lower into named strokes, chords and literal text', () {
    expect(terminalStroke(LogicalKeyboardKey.arrowUp, null, modShift), (
      key: 'up',
      modifiers: modShift,
      literal: false,
    ));
    // Enter reports a control character; the named key wins.
    expect(terminalStroke(LogicalKeyboardKey.enter, '\n', 0), (
      key: 'enter',
      modifiers: 0,
      literal: false,
    ));
    expect(terminalStroke(LogicalKeyboardKey.keyC, null, modControl), (
      key: 'c',
      modifiers: modControl,
      literal: false,
    ));
    expect(terminalStroke(LogicalKeyboardKey.keyF, 'F', modAlt | modShift), (
      key: 'F',
      modifiers: modAlt | modShift,
      literal: false,
    ));
    // Shift is consumed by the produced character, not sent as a modifier.
    expect(terminalStroke(LogicalKeyboardKey.keyA, 'A', modShift), (
      key: 'A',
      modifiers: 0,
      literal: true,
    ));
    // Modifier-only presses and control characters stay with the system.
    expect(terminalStroke(LogicalKeyboardKey.shiftLeft, null, modShift), null);
    expect(
      terminalStroke(LogicalKeyboardKey.controlLeft, null, modControl),
      null,
    );
    expect(terminalStroke(LogicalKeyboardKey.audioVolumeUp, null, 0), null);
    expect(terminalStroke(LogicalKeyboardKey.keyA, '\u0001', 0), null);
  });
}
