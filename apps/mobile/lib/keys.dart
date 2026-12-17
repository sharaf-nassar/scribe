import 'package:flutter/services.dart';

/// Modifier bits shared with `scribe_remote_core::keyboard::Modifiers`.
const modShift = 1, modAlt = 2, modControl = 4;

/// Terminal input waiting to be sent: literal text, or one named key stroke.
typedef Stroke = ({String key, int modifiers, bool literal});

final _named = <LogicalKeyboardKey, String>{
  LogicalKeyboardKey.enter: 'enter',
  LogicalKeyboardKey.numpadEnter: 'enter',
  LogicalKeyboardKey.tab: 'tab',
  LogicalKeyboardKey.escape: 'escape',
  LogicalKeyboardKey.backspace: 'backspace',
  LogicalKeyboardKey.arrowUp: 'up',
  LogicalKeyboardKey.arrowDown: 'down',
  LogicalKeyboardKey.arrowLeft: 'left',
  LogicalKeyboardKey.arrowRight: 'right',
  LogicalKeyboardKey.home: 'home',
  LogicalKeyboardKey.end: 'end',
  LogicalKeyboardKey.insert: 'insert',
  LogicalKeyboardKey.delete: 'delete',
  LogicalKeyboardKey.pageUp: 'pageup',
  LogicalKeyboardKey.pageDown: 'pagedown',
  LogicalKeyboardKey.f1: 'f1',
  LogicalKeyboardKey.f2: 'f2',
  LogicalKeyboardKey.f3: 'f3',
  LogicalKeyboardKey.f4: 'f4',
  LogicalKeyboardKey.f5: 'f5',
  LogicalKeyboardKey.f6: 'f6',
  LogicalKeyboardKey.f7: 'f7',
  LogicalKeyboardKey.f8: 'f8',
  LogicalKeyboardKey.f9: 'f9',
  LogicalKeyboardKey.f10: 'f10',
  LogicalKeyboardKey.f11: 'f11',
  LogicalKeyboardKey.f12: 'f12',
};

/// The terminal stroke for a key press, or null to leave the key to the
/// system. [held] is the modifier bits down, latched ones included.
Stroke? terminalStroke(LogicalKeyboardKey key, String? character, int held) {
  final named = _named[key];
  if (named != null) return (key: named, modifiers: held, literal: false);
  if (held & (modAlt | modControl) != 0) {
    // shortcut: AltGr counts as Alt, so AltGr-composed characters are sent as
    // Alt chords; upgrade when a layout that needs AltGr is supported.
    // Letter labels are upper case; the token is the glyph Shift selects.
    final label = held & modShift != 0
        ? key.keyLabel
        : key.keyLabel.toLowerCase();
    return label.runes.length == 1
        ? (key: label, modifiers: held, literal: false)
        : null;
  }
  if (character == null ||
      character.isEmpty ||
      character.runes.any(
        (rune) => rune < 0x20 || (rune >= 0x7f && rune < 0xa0),
      )) {
    return null;
  }
  // Shift is already part of the character the layout produced.
  return (key: character, modifiers: 0, literal: true);
}
