import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'connection.dart';
import 'device.dart';
import 'keys.dart';
import 'src/rust/api/simple.dart';
import 'theme.dart';
import 'widgets.dart';

/// The keys a phone keyboard lacks, anchored above it while this phone
/// controls the session.
class KeyRow extends StatelessWidget {
  const KeyRow({
    super.key,
    required this.connection,
    required this.keyboardOpen,
    required this.onKeyboard,
    required this.onMore,
  });
  final Connection connection;
  final bool keyboardOpen;
  final VoidCallback onKeyboard;
  final VoidCallback onMore;

  static const height = 48.0;

  @override
  Widget build(BuildContext context) {
    final link = connection;
    final keys = <Widget>[
      _Key(
        label: 'esc',
        spoken: 'Escape',
        onPressed: () => link.press(TerminalKey.escape),
      ),
      _Key(
        label: 'tab',
        spoken: 'Tab',
        onPressed: () => link.press(TerminalKey.tab),
      ),
      for (final (label, bit, spoken) in const [
        ('ctrl', modControl, 'Control'),
        ('alt', modAlt, 'Alt'),
      ])
        _Key(
          key: ValueKey('modifier-$label'),
          label: label,
          spoken: link.lockedMods & bit != 0
              ? '$spoken modifier, locked'
              : '$spoken modifier for the next key',
          armed: link.mods & bit != 0,
          locked: link.lockedMods & bit != 0,
          toggle: true,
          onPressed: () => link.toggleModifier(bit),
        ),
      for (final (label, key) in const [
        ('←', TerminalKey.left),
        ('↓', TerminalKey.down),
        ('↑', TerminalKey.up),
        ('→', TerminalKey.right),
      ])
        _Key(
          label: label,
          spoken: 'Arrow ${key.name}',
          onPressed: () => link.press(key),
          onRepeat: () => link.press(key, repeat: true),
        ),
      _Key(
        key: const ValueKey('more-keys'),
        icon: Glyph.more,
        spoken: 'More keys and actions',
        onRelease: true,
        onPressed: onMore,
      ),
      _Key(
        key: const ValueKey('toggle-keyboard'),
        icon: keyboardOpen ? Glyph.down : Glyph.keyboard,
        spoken: keyboardOpen ? 'Hide keyboard' : 'Show keyboard',
        onRelease: true,
        onPressed: onKeyboard,
      ),
    ];
    return Container(
      height: height,
      decoration: const BoxDecoration(
        color: Shade.ground,
        border: Border(top: BorderSide(color: Shade.hairline)),
      ),
      child: Row(
        children: [
          for (final (index, key) in keys.indexed) ...[
            if (index > 0) const VerticalDivider(width: 1, thickness: 1),
            Expanded(child: key),
          ],
        ],
      ),
    );
  }
}

class _Key extends StatefulWidget {
  const _Key({
    super.key,
    this.label,
    this.icon,
    required this.spoken,
    required this.onPressed,
    this.onRepeat,
    this.onRelease = false,
    this.armed = false,
    this.locked = false,
    this.toggle = false,
  });
  final String? label;
  final Glyph? icon;
  final String spoken;
  final VoidCallback onPressed;

  /// Fired repeatedly while the key is held.
  final VoidCallback? onRepeat;

  /// Act when the finger lifts. Keys that type fire on touch-down as a
  /// keyboard's do; one that opens a sheet must not, because the new route
  /// cancels the touch that is still down.
  final bool onRelease;
  final bool armed;
  final bool locked;
  final bool toggle;

  @override
  State<_Key> createState() => _KeyState();
}

class _KeyState extends State<_Key> {
  Timer? _repeat;
  bool _down = false;

  void _press(TapDownDetails _) {
    setState(() => _down = true);
    HapticFeedback.selectionClick();
    if (widget.onRelease) return;
    widget.onPressed();
    final repeat = widget.onRepeat;
    if (repeat != null) {
      _repeat = Timer(const Duration(milliseconds: 380), () {
        _repeat = Timer.periodic(
          const Duration(milliseconds: 60),
          (_) => repeat(),
        );
      });
    }
  }

  void _release() {
    _repeat?.cancel();
    if (mounted) setState(() => _down = false);
  }

  @override
  void dispose() {
    _repeat?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final on = widget.armed;
    final ink = on ? Shade.ground : Shade.dim;
    return Semantics(
      button: true,
      label: widget.spoken,
      toggled: widget.toggle ? on : null,
      onTap: widget.onPressed,
      excludeSemantics: true,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTapDown: _press,
        onTapUp: (_) {
          _release();
          if (widget.onRelease) widget.onPressed();
        },
        onTapCancel: _release,
        child: ColoredBox(
          color: on
              ? Shade.live
              : _down
              ? Shade.wash
              : Colors.transparent,
          child: Stack(
            fit: StackFit.expand,
            alignment: Alignment.center,
            children: [
              Center(
                child: widget.icon != null
                    ? GlyphIcon(widget.icon!, size: 20, color: ink)
                    : Text(
                        widget.label!,
                        maxLines: 1,
                        softWrap: false,
                        textScaler: TextScaler.noScaling,
                        style: Face.key.copyWith(color: ink),
                      ),
              ),
              // A bar under the label marks a modifier that stays on.
              if (widget.locked)
                Align(
                  alignment: const Alignment(0, .62),
                  child: Container(width: 14, height: 2, color: Shade.ground),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

const _chords = [
  ('^C', 'c', 'Control C, interrupt'),
  ('^D', 'd', 'Control D, end of input'),
  ('^Z', 'z', 'Control Z, suspend'),
  ('^L', 'l', 'Control L, clear'),
  ('^R', 'r', 'Control R, search history'),
  ('^A', 'a', 'Control A, start of line'),
];

const _named = [
  ('home', TerminalKey.home, 'Home'),
  ('end', TerminalKey.end, 'End'),
  ('pgup', TerminalKey.pageUp, 'Page up'),
  ('pgdn', TerminalKey.pageDown, 'Page down'),
  ('ins', TerminalKey.insert, 'Insert'),
  ('del', TerminalKey.delete, 'Delete'),
];

const _function = [
  TerminalKey.f1,
  TerminalKey.f2,
  TerminalKey.f3,
  TerminalKey.f4,
  TerminalKey.f5,
  TerminalKey.f6,
  TerminalKey.f7,
  TerminalKey.f8,
  TerminalKey.f9,
  TerminalKey.f10,
  TerminalKey.f11,
  TerminalKey.f12,
];

const _symbols = ['~', '|', '/', '\\', '-', '_', '`', '&', '<', '>', '*', '\$'];

/// Every key the row has no room for, with the two ways of sending a block
/// of text. Keys send as they are tapped and the sheet stays open, half the
/// screen high and undimmed, so their effect on the terminal is visible.
Future<void> showMoreKeys(
  BuildContext context,
  Connection link, {
  required VoidCallback onCompose,
  required VoidCallback onPaste,
}) => showModalBottomSheet<void>(
  context: context,
  barrierColor: Colors.transparent,
  shape: const Border(top: BorderSide(color: Shade.edge)),
  builder: (context) => SafeArea(
    child: SingleChildScrollView(
      padding: const EdgeInsets.only(top: 8, bottom: 16),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 8, 16, 4),
            child: Row(
              children: [
                for (final (name, label, action) in [
                  ('compose', 'Compose', onCompose),
                  ('paste', 'Paste', onPaste),
                ]) ...[
                  if (name == 'paste') const SizedBox(width: 8),
                  Expanded(
                    child: OutlinedButton(
                      key: ValueKey(name),
                      onPressed: () {
                        Navigator.pop(context);
                        action();
                      },
                      child: Text(label),
                    ),
                  ),
                ],
              ],
            ),
          ),
          _KeyGrid([
            for (final (label, key, spoken) in _chords)
              (label, spoken, () => link.chord(key, modControl)),
            for (final (label, key, spoken) in _named)
              (label, spoken, () => link.press(key)),
          ]),
          _KeyGrid([
            for (final (index, key) in _function.indexed)
              ('F${index + 1}', 'F ${index + 1}', () => link.press(key)),
          ]),
          _KeyGrid([
            for (final symbol in _symbols)
              (symbol, symbol, () => link.type(symbol)),
          ]),
        ],
      ),
    ),
  ),
);

class _KeyGrid extends StatelessWidget {
  const _KeyGrid(this.keys);
  final List<(String, String, VoidCallback)> keys;

  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.fromLTRB(16, 8, 16, 0),
    child: LayoutBuilder(
      builder: (context, constraints) {
        // Six to a row on a phone, each at least a full touch target.
        final width = (constraints.maxWidth - 5 * 8) / 6;
        return Wrap(
          spacing: 8,
          runSpacing: 8,
          children: [
            for (final (label, spoken, send) in keys)
              SizedBox(
                width: width,
                height: 48,
                child: Semantics(
                  button: true,
                  label: spoken,
                  excludeSemantics: true,
                  child: OutlinedButton(
                    style: OutlinedButton.styleFrom(
                      padding: EdgeInsets.zero,
                      foregroundColor: Shade.text,
                    ),
                    onPressed: () {
                      HapticFeedback.selectionClick();
                      send();
                    },
                    child: Text(
                      label,
                      textScaler: TextScaler.noScaling,
                      style: Face.key.copyWith(color: Shade.text),
                    ),
                  ),
                ),
              ),
          ],
        );
      },
    ),
  );
}

/// A multi-line draft for prompts and anything easier to write with
/// autocorrect or dictation. Nothing leaves the phone until it is sent.
class ComposeSheet extends StatefulWidget {
  const ComposeSheet(this.connection, {super.key});
  final Connection connection;

  @override
  State<ComposeSheet> createState() => _ComposeSheetState();
}

class _ComposeSheetState extends State<ComposeSheet> {
  final _draft = TextEditingController();
  bool _sending = false;

  @override
  void dispose() {
    _draft.dispose();
    super.dispose();
  }

  Future<void> _send({required bool submit}) async {
    final text = _draft.text;
    if (text.isEmpty && !submit) return;
    setState(() => _sending = true);
    final sent = await widget.connection.sendText(text, submit: submit);
    if (!mounted) return;
    if (sent) {
      Navigator.pop(context);
    } else {
      setState(() => _sending = false);
    }
  }

  @override
  Widget build(BuildContext context) => SheetBody(
    title: 'Compose',
    message:
        'Write here with autocorrect or dictation. It stays on $thisDevice until you send it.',
    children: [
      TextField(
        key: const ValueKey('compose-input'),
        controller: _draft,
        autofocus: true,
        minLines: 3,
        maxLines: 8,
        readOnly: _sending,
        keyboardType: TextInputType.multiline,
        textCapitalization: TextCapitalization.sentences,
        style: Face.title.copyWith(fontWeight: FontWeight.w400, height: 1.45),
        decoration: const InputDecoration(hintText: 'Message or command'),
      ),
      const SizedBox(height: 16),
      Row(
        children: [
          Expanded(
            child: OutlinedButton(
              key: const ValueKey('compose-insert'),
              onPressed: _sending ? null : () => _send(submit: false),
              child: const Text('Insert'),
            ),
          ),
          const SizedBox(width: 12),
          Expanded(
            child: FilledButton(
              key: const ValueKey('compose-send'),
              onPressed: _sending ? null : () => _send(submit: true),
              child: const Text('Send', semanticsLabel: 'Send and press Enter'),
            ),
          ),
        ],
      ),
    ],
  );
}
