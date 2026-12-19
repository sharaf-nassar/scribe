import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/keys.dart';
import 'package:scribe_mobile/src/rust/api/simple.dart';

void main() {
  test('hardware keys lower into named strokes, chords and literal text', () {
    expect(terminalStroke(LogicalKeyboardKey.arrowUp, null, modShift), (
      text: '',
      key: TerminalKey.up,
      modifiers: modShift,
    ));
    // Enter reports a control character; the named key wins.
    expect(terminalStroke(LogicalKeyboardKey.enter, '\n', 0), (
      text: '',
      key: TerminalKey.enter,
      modifiers: 0,
    ));
    final interrupt = terminalStroke(LogicalKeyboardKey.keyC, null, modControl);
    expect(interrupt, (text: 'c', key: null, modifiers: modControl));
    expect(interrupt!.literal, isFalse);
    expect(interrupt.held, const Held(shift: false, alt: false, control: true));
    expect(terminalStroke(LogicalKeyboardKey.keyF, 'F', modAlt | modShift), (
      text: 'F',
      key: null,
      modifiers: modAlt | modShift,
    ));
    // Shift is consumed by the produced character, not sent as a modifier.
    final typed = terminalStroke(LogicalKeyboardKey.keyA, 'A', modShift);
    expect(typed, (text: 'A', key: null, modifiers: 0));
    expect(typed!.literal, isTrue);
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
