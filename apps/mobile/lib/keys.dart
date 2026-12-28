import 'package:flutter/services.dart';

import 'src/rust/api/simple.dart';

/// The modifier keys held with a stroke, as bits the app combines. They are
/// spelled out as [Held] where a stroke leaves for the session.
const modShift = 1, modAlt = 2, modControl = 4;

/// Terminal input waiting to be sent. One of three things: a [key] that is
/// not a character; [text] of one character pressed with [modifiers] held,
/// such as Control and c; or, with neither, literal [text] to type.
typedef Stroke = ({String text, TerminalKey? key, int modifiers});

extension StrokeKind on Stroke {
  /// Typed text, which travels with the characters around it.
  bool get literal => key == null && modifiers == 0;

  Held get held => Held(
    shift: modifiers & modShift != 0,
    alt: modifiers & modAlt != 0,
    control: modifiers & modControl != 0,
  );
}

final _named = <LogicalKeyboardKey, TerminalKey>{
  LogicalKeyboardKey.enter: TerminalKey.enter,
  LogicalKeyboardKey.numpadEnter: TerminalKey.enter,
  LogicalKeyboardKey.tab: TerminalKey.tab,
  LogicalKeyboardKey.escape: TerminalKey.escape,
  LogicalKeyboardKey.backspace: TerminalKey.backspace,
  LogicalKeyboardKey.arrowUp: TerminalKey.up,
  LogicalKeyboardKey.arrowDown: TerminalKey.down,
  LogicalKeyboardKey.arrowLeft: TerminalKey.left,
  LogicalKeyboardKey.arrowRight: TerminalKey.right,
  LogicalKeyboardKey.home: TerminalKey.home,
  LogicalKeyboardKey.end: TerminalKey.end,
  LogicalKeyboardKey.insert: TerminalKey.insert,
  LogicalKeyboardKey.delete: TerminalKey.delete,
  LogicalKeyboardKey.pageUp: TerminalKey.pageUp,
  LogicalKeyboardKey.pageDown: TerminalKey.pageDown,
  LogicalKeyboardKey.f1: TerminalKey.f1,
  LogicalKeyboardKey.f2: TerminalKey.f2,
  LogicalKeyboardKey.f3: TerminalKey.f3,
  LogicalKeyboardKey.f4: TerminalKey.f4,
  LogicalKeyboardKey.f5: TerminalKey.f5,
  LogicalKeyboardKey.f6: TerminalKey.f6,
  LogicalKeyboardKey.f7: TerminalKey.f7,
  LogicalKeyboardKey.f8: TerminalKey.f8,
  LogicalKeyboardKey.f9: TerminalKey.f9,
  LogicalKeyboardKey.f10: TerminalKey.f10,
  LogicalKeyboardKey.f11: TerminalKey.f11,
  LogicalKeyboardKey.f12: TerminalKey.f12,
};

/// The terminal stroke for a key press, or null to leave the key to the
/// system. [held] is the modifier bits down, latched ones included. [altGr]
/// is the key that picks a layout's extra characters, which [held] leaves out.
Stroke? terminalStroke(
  LogicalKeyboardKey key,
  String? character,
  int held, {
  bool altGr = false,
}) {
  final named = _named[key];
  if (altGr) {
    if (named == null && held & modControl == 0 && _printable(character)) {
      // Shift helped pick the character, so only a latched Alt is left.
      return (text: character!, key: null, modifiers: held & modAlt);
    }
    // The layout has nothing extra on this key, so AltGr is a plain Alt.
    held |= modAlt;
  }
  if (named != null) return (text: '', key: named, modifiers: held);
  if (held & (modAlt | modControl) != 0) {
    // Letter labels are upper case; the token is the glyph Shift selects.
    final label = held & modShift != 0
        ? key.keyLabel
        : key.keyLabel.toLowerCase();
    return label.runes.length == 1
        ? (text: label, key: null, modifiers: held)
        : null;
  }
  if (!_printable(character)) return null;
  // Shift is already part of the character the layout produced.
  return (text: character!, key: null, modifiers: 0);
}

bool _printable(String? character) =>
    character != null &&
    character.isNotEmpty &&
    !character.runes.any(
      (rune) => rune < 0x20 || (rune >= 0x7f && rune < 0xa0),
    );
