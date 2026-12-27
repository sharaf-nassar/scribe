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

  test('AltGr types what the layout puts on it and is Alt elsewhere', () {
    Stroke? altGr(LogicalKeyboardKey key, String? character, int held) =>
        terminalStroke(key, character, held, altGr: true);

    // A German keyboard: AltGr and q, and AltGr, Shift and sharp s.
    final at = altGr(LogicalKeyboardKey.keyQ, '@', 0);
    expect(at, (text: '@', key: null, modifiers: 0));
    expect(at!.literal, isTrue);
    expect(altGr(LogicalKeyboardKey.minus, '\u1e9e', modShift), (
      text: '\u1e9e',
      key: null,
      modifiers: 0,
    ));
    // Alt latched on the key row still applies to the composed character.
    expect(altGr(LogicalKeyboardKey.keyQ, '@', modAlt), (
      text: '@',
      key: null,
      modifiers: modAlt,
    ));
    // Nothing on the key, a named key, or Control held: a plain Alt.
    expect(altGr(LogicalKeyboardKey.keyF, null, 0), (
      text: 'f',
      key: null,
      modifiers: modAlt,
    ));
    expect(altGr(LogicalKeyboardKey.arrowLeft, null, 0), (
      text: '',
      key: TerminalKey.left,
      modifiers: modAlt,
    ));
    expect(altGr(LogicalKeyboardKey.keyQ, '@', modControl), (
      text: 'q',
      key: null,
      modifiers: modAlt | modControl,
    ));
  });
}
