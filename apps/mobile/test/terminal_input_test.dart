import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/terminal_input.dart';
import 'package:scribe_mobile/terminal_screen.dart';

void main() {
  testWidgets('the keyboard reaches the session as it is typed', (
    tester,
  ) async {
    final events = <String>[];
    final keyboard = TerminalKeyboard(
      onText: (text) => events.add('text $text'),
      onKey: (key) => events.add('key ${key.name}'),
      onComposing: (text) {
        if (text.isNotEmpty) events.add('composing $text');
      },
    );
    addTearDown(keyboard.hide);
    keyboard.show();
    expect(tester.testTextInput.isVisible, isTrue);
    // The hidden buffer opens as padding, so Backspace always has a target.
    final padding = tester.testTextInput.editingState!['text'] as String;
    expect(padding.length, greaterThan(8));
    void edit(String text, {TextRange composing = TextRange.empty, int? at}) {
      tester.testTextInput.updateEditingValue(
        TextEditingValue(
          text: text,
          selection: TextSelection.collapsed(offset: at ?? text.length),
          composing: composing,
        ),
      );
    }

    edit('${padding}l');
    edit('${padding}ls');
    expect(events, ['text l', 'text s']);
    events.clear();
    // Text still being composed stays on the phone until it is committed.
    edit(
      '${padding}lsni',
      composing: TextRange(start: padding.length + 2, end: padding.length + 4),
    );
    expect(events, ['composing ni']);
    events.clear();
    edit('${padding}ls\u4f60');
    expect(events, ['text \u4f60']);
    events.clear();
    // One deletion per character removed, an emoji counting once.
    edit('${padding}ls');
    edit('${padding}ls\u{1f600}');
    edit('${padding}l');
    expect(events, [
      'key backspace',
      'text \u{1f600}',
      'key backspace',
      'key backspace',
    ]);
    events.clear();
    // Enter arrives as an action or as a line break, never as text.
    await tester.testTextInput.receiveAction(TextInputAction.newline);
    edit('${padding}l\nx');
    expect(events, ['key enter', 'key enter', 'text x']);
    events.clear();
    // Moving the keyboard's cursor moves the terminal's instead.
    edit('${padding}l\nx', at: padding.length + 1);
    expect(events, ['key left', 'key left']);
    events.clear();
    // An iPhone reports a drag on its space bar instead: one arrow per
    // column of travel, back again as the finger returns, and never up or
    // down.
    void drag(FloatingCursorDragState state, [Offset? offset]) =>
        keyboard.updateFloatingCursor(
          RawFloatingCursorPoint(state: state, offset: offset),
        );
    drag(FloatingCursorDragState.Start, Offset.zero);
    drag(FloatingCursorDragState.Update, const Offset(-25, 40));
    drag(FloatingCursorDragState.Update, const Offset(-31, -40));
    drag(FloatingCursorDragState.Update, const Offset(4, 0));
    drag(FloatingCursorDragState.End);
    expect(events, [
      'key left',
      'key left',
      'key left',
      'key right',
      'key right',
      'key right',
    ]);
    events.clear();
    // The next drag starts from where it begins, not where the last ended.
    drag(FloatingCursorDragState.Start, Offset.zero);
    drag(FloatingCursorDragState.Update, const Offset(12, 0));
    drag(FloatingCursorDragState.End);
    expect(events, ['key right']);
    events.clear();
    // Deleting into the padding still deletes, and the padding is restored.
    edit(padding.substring(0, 2));
    expect(events.where((event) => event == 'key backspace').length, 65);
    expect(tester.testTextInput.editingState!['text'], padding);
  });

  test('only an iPhone sends one pasted line without asking again', () {
    addTearDown(() => debugDefaultTargetPlatformOverride = null);
    expect(confirmsPaste('ls -la'), isTrue);
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    expect(confirmsPaste('ls -la\tsrc'), isFalse);
    // A line break of either kind can run a command, so it is still shown.
    expect(confirmsPaste('ls\n'), isTrue);
    expect(confirmsPaste('ls\rpwd'), isTrue);
  });

  testWidgets('an iPhone\'s Return is sent once however it is reported', (
    tester,
  ) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final events = <String>[];
    final keyboard = TerminalKeyboard(
      onText: (text) => events.add('text $text'),
      onKey: (key) => events.add('key ${key.name}'),
      onComposing: (_) {},
    );
    keyboard.show();
    // An iPhone has no key without an action.
    expect(
      tester.testTextInput.setClientArgs!['inputAction'],
      'TextInputAction.newline',
    );
    final padding = tester.testTextInput.editingState!['text'] as String;
    void edit(String text) => tester.testTextInput.updateEditingValue(
      TextEditingValue(
        text: text,
        selection: TextSelection.collapsed(offset: text.length),
      ),
    );
    // As an action alone.
    await tester.testTextInput.receiveAction(TextInputAction.newline);
    expect(events, ['key enter']);
    events.clear();
    // As an action and the line break it types: still one.
    await tester.testTextInput.receiveAction(TextInputAction.newline);
    edit('$padding\n');
    expect(events, ['key enter']);
    events.clear();
    // A line break with no action before it is a Return of its own.
    edit('$padding\n\nls');
    expect(events, ['key enter', 'text ls']);
    keyboard.hide();
    debugDefaultTargetPlatformOverride = null;
  });
}
