import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import 'src/rust/api/simple.dart';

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

  /// A key the keyboard stands for: Backspace, Enter, or an arrow.
  final ValueChanged<TerminalKey> onKey;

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
        TextInputConfiguration(
          // A password-style field is the one input type keyboards neither
          // predict, correct nor learn from, and it brings a number row.
          inputType: TextInputType.visiblePassword,
          // An iPhone has no key without an action; this one keeps the
          // key's ordinary Return label.
          inputAction: defaultTargetPlatform == TargetPlatform.iOS
              ? TextInputAction.newline
              : TextInputAction.none,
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
          onKey(moved < 0 ? TerminalKey.left : TerminalKey.right);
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
      onKey(TerminalKey.backspace);
    }
    final lines = text.substring(same).split('\n');
    // An iPhone may report one press of Return twice, as an action and as
    // the line break it types; the action has already sent it.
    final reported = _returned;
    _returned = null;
    var breaks =
        reported != null &&
            DateTime.now().difference(reported) < _sameReturn &&
            lines.length > 1 &&
            lines.first.isEmpty
        ? -1
        : 0;
    for (var index = 0; index < lines.length; index++) {
      if (index > 0 && ++breaks > 0) onKey(TerminalKey.enter);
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

  /// How soon after its action a line break is the same press of Return.
  static const _sameReturn = Duration(milliseconds: 250);

  /// When Return last arrived as an action.
  DateTime? _returned;

  @override
  void performAction(TextInputAction action) {
    if (defaultTargetPlatform == TargetPlatform.iOS) _returned = DateTime.now();
    onKey(TerminalKey.enter);
  }

  @override
  void connectionClosed() {
    _connection = null;
    onComposing('');
  }

  @override
  void performPrivateCommand(String action, Map<String, dynamic> data) {}

  /// How far a finger travels along an iPhone's space bar per column.
  static const _columnDrag = 10.0;

  /// Columns already sent for the drag in progress.
  int _dragged = 0;

  /// An iPhone moves its cursor by dragging on the space bar, and reports
  /// the drag here instead of as a selection change. It moves the terminal's
  /// cursor along the line; a drift up or down is not a history key.
  @override
  void updateFloatingCursor(RawFloatingCursorPoint point) {
    if (point.state != FloatingCursorDragState.Update) {
      _dragged = 0;
      return;
    }
    final columns = ((point.offset?.dx ?? 0) / _columnDrag).truncate();
    final key = columns < _dragged ? TerminalKey.left : TerminalKey.right;
    for (var steps = (columns - _dragged).abs(); steps > 0; steps--) {
      onKey(key);
    }
    _dragged = columns;
  }

  @override
  void showAutocorrectionPromptRect(int start, int end) {}
}
