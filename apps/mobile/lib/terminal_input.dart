import 'dart:async';

import 'package:flutter/services.dart';

/// The on-screen keyboard wired straight to the session: every committed
/// character, deletion and Enter leaves as it happens, with no draft field.
///
/// The keyboard edits a hidden buffer that starts as padding, so there is
/// always something for Backspace to delete; only the difference from the
/// last committed buffer is forwarded. Text still being composed stays local
/// until the keyboard commits it.
class TerminalKeyboard with TextInputClient {
  TerminalKeyboard({
    required this.onText,
    required this.onKey,
    required this.onComposing,
  });

  /// Committed characters, in order.
  final ValueChanged<String> onText;

  /// A named key: `backspace`, `enter`, `left` or `right`.
  final ValueChanged<String> onKey;

  /// Text the keyboard is still composing; empty when there is none.
  final ValueChanged<String> onComposing;

  static final _padding = ' ' * 64;
  static final _rest = TextEditingValue(
    text: _padding,
    selection: TextSelection.collapsed(offset: _padding.length),
  );

  TextInputConnection? _connection;
  TextEditingValue _value = _rest;
  String _committed = _padding;
  Timer? _refill;

  bool get attached => _connection?.attached ?? false;

  void show() {
    if (!attached) {
      _connection = TextInput.attach(
        this,
        const TextInputConfiguration(
          // A password-style field is the one input type keyboards neither
          // predict, correct nor learn from, and it brings a number row.
          inputType: TextInputType.visiblePassword,
          inputAction: TextInputAction.none,
          autocorrect: false,
          enableSuggestions: false,
          enableIMEPersonalizedLearning: false,
          smartDashesType: SmartDashesType.disabled,
          smartQuotesType: SmartQuotesType.disabled,
          keyboardAppearance: Brightness.dark,
        ),
      );
      _reset();
    }
    _connection!.show();
  }

  void hide() {
    _refill?.cancel();
    _connection?.close();
    _connection = null;
    onComposing('');
  }

  void _reset() {
    _value = _rest;
    _committed = _padding;
    if (attached) _connection!.setEditingState(_rest);
  }

  @override
  TextEditingValue get currentTextEditingValue => _value;

  @override
  AutofillScope? get currentAutofillScope => null;

  @override
  void updateEditingValue(TextEditingValue value) {
    _value = value;
    final composing = value.composing;
    if (composing.isValid && !composing.isCollapsed) {
      onComposing(composing.textInside(value.text));
      return;
    }
    onComposing('');
    final text = value.text;
    if (text == _committed) {
      // Moving the keyboard's own cursor (a space-bar swipe) moves the
      // terminal's instead; ours stays at the end of the buffer.
      final moved = value.selection.baseOffset - text.length;
      if (value.selection.isValid && moved != 0) {
        for (var count = moved.abs().clamp(0, 32); count > 0; count--) {
          onKey(moved < 0 ? 'left' : 'right');
        }
        _value = value.copyWith(
          selection: TextSelection.collapsed(offset: text.length),
        );
        _connection?.setEditingState(_value);
      }
      return;
    }
    var same = 0;
    while (same < text.length &&
        same < _committed.length &&
        text.codeUnitAt(same) == _committed.codeUnitAt(same)) {
      same++;
    }
    for (final _ in _committed.substring(same).runes) {
      onKey('backspace');
    }
    final lines = text.substring(same).split('\n');
    for (var index = 0; index < lines.length; index++) {
      if (index > 0) onKey('enter');
      if (lines[index].isNotEmpty) onText(lines[index]);
    }
    _committed = text;
    // Top the padding back up while the keyboard is idle: resetting the
    // buffer restarts the keyboard's input, which must not land mid-word.
    _refill?.cancel();
    if (text.length < 4) {
      _reset();
    } else if (text.length < 16 || text.length > 512) {
      _refill = Timer(const Duration(milliseconds: 600), _reset);
    }
  }

  @override
  void performAction(TextInputAction action) => onKey('enter');

  @override
  void connectionClosed() {
    _connection = null;
    onComposing('');
  }

  @override
  void performPrivateCommand(String action, Map<String, dynamic> data) {}

  @override
  void updateFloatingCursor(RawFloatingCursorPoint point) {}

  @override
  void showAutocorrectionPromptRect(int start, int end) {}
}
