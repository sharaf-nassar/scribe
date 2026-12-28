import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'connection.dart';
import 'device.dart';
import 'key_row.dart';
import 'project_bar.dart';
import 'src/rust/api/simple.dart';
import 'terminal_input.dart';
import 'terminal_view.dart';
import 'theme.dart';
import 'widgets.dart';

/// Whether a paste is shown for confirming before it is sent. iOS asks its
/// own question before it hands over a clipboard another app filled, and one
/// line runs nothing until Enter, so asking again there repeats the question.
bool confirmsPaste(String text) =>
    defaultTargetPlatform != TargetPlatform.iOS ||
    text.contains(RegExp(r'[\n\r]'));

/// One session, full screen: watch it, and type straight into it where the
/// computer shares it or after taking control.
class TerminalScreen extends StatefulWidget {
  const TerminalScreen(this.connection, {super.key});
  final Connection connection;

  @override
  State<TerminalScreen> createState() => _TerminalScreenState();
}

class _TerminalScreenState extends State<TerminalScreen> {
  Connection get _link => widget.connection;
  late final _keyboard = TerminalKeyboard(
    onText: _link.type,
    onKey: _link.press,
    onComposing: (text) => _composing.value = text,
  );
  final _composing = ValueNotifier('');
  Size _area = Size.zero;
  // The size to return to when fit-width is switched off.
  double? _beforeFit;
  Timer? _hudTimer;
  bool _hud = false;
  bool _scrollApp = false;
  static const _gutter = 6.0;

  @override
  void initState() {
    super.initState();
    FocusManager.instance.addEarlyKeyEventHandler(_onKey);
    _link.addListener(_controlChanged);
  }

  @override
  void dispose() {
    FocusManager.instance.removeEarlyKeyEventHandler(_onKey);
    _link.removeListener(_controlChanged);
    _keyboard.hide();
    _hudTimer?.cancel();
    _composing.dispose();
    super.dispose();
  }

  /// Hardware keys type straight into the controlled session, unless a
  /// sheet on top is using the keyboard itself.
  KeyEventResult _onKey(KeyEvent event) =>
      ModalRoute.of(context)?.isCurrent == true && _link.hardwareKey(event)
      ? KeyEventResult.handled
      : KeyEventResult.ignored;

  void _controlChanged() {
    // The keyboard never outlives whatever lets it type.
    if (!_link.canType && _keyboard.attached) _keyboard.hide();
    if (!_link.canType || _link.frame?.wheel != true) _scrollApp = false;
  }

  Future<void> _toggleControl() async {
    final asked = !_link.controlling && _link.control?.pending != true;
    await _link.toggleControl();
    if (asked && mounted && _link.controlling) _keyboard.show();
  }

  void _setFontSize(double size, {bool fromPinch = false}) {
    setState(() {
      _link.fontSize = size.clamp(
        SessionViewport.minFontSize,
        SessionViewport.maxFontSize,
      );
      if (fromPinch) _beforeFit = null;
      _hud = true;
    });
    _hudTimer?.cancel();
    _hudTimer = Timer(const Duration(milliseconds: 900), () {
      if (mounted) setState(() => _hud = false);
    });
  }

  void _toggleFit() {
    final frame = _link.frame;
    if (frame == null || _area.isEmpty) return;
    final before = _beforeFit;
    if (before != null) {
      _setFontSize(before);
      setState(() => _beforeFit = null);
    } else {
      final current = _link.fontSize;
      _setFontSize(SessionViewport.fitFontSize(frame.columns, _area.width));
      setState(() => _beforeFit = current);
    }
  }

  /// The cells this phone shows at the current text size with the keyboard
  /// away. Used only for the explicit resize of a controlled session.
  (int, int) get _phoneCells {
    final cell = SessionViewport.cellFor(_link.fontSize);
    final height = _area.height + MediaQuery.viewInsetsOf(context).bottom;
    return (
      (_area.width / cell.width).floor().clamp(20, 400),
      (height / cell.height).floor().clamp(5, 200),
    );
  }

  Future<void> _paste() async {
    final text = (await Clipboard.getData(Clipboard.kTextPlain))?.text ?? '';
    if (!mounted || !_link.canType) return;
    final problem = pasteProblem(text: text);
    if (problem != null) return _link.report(problem);
    if (!confirmsPaste(text)) {
      await _link.sendPaste(text);
      return;
    }
    final lines = '\n'.allMatches(text).length + 1;
    final confirmed = await showModalBottomSheet<bool>(
      context: context,
      isScrollControlled: true,
      builder: (context) => SheetBody(
        title: 'Paste into this session?',
        message: lines > 1
            ? '$lines lines. Line breaks can run commands as they arrive.'
            : null,
        children: [
          Container(
            constraints: const BoxConstraints(maxHeight: 220),
            padding: const EdgeInsets.all(12),
            decoration: BoxDecoration(
              border: Border.all(color: Shade.edge),
              borderRadius: BorderRadius.circular(4),
            ),
            child: SingleChildScrollView(
              child: Text(
                text,
                style: SessionViewport.styleFor(13).copyWith(color: Shade.text),
              ),
            ),
          ),
          const SizedBox(height: 12),
          SheetActions(
            cancel: 'Cancel',
            confirm: 'Paste',
            confirmKey: const ValueKey('confirm-paste'),
            onConfirm: () => Navigator.pop(context, true),
          ),
        ],
      ),
    );
    if (confirmed == true && mounted) await _link.sendPaste(text);
  }

  void _compose() => showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    builder: (context) => ComposeSheet(_link),
  );

  void _copy() {
    final frame = _link.frame;
    if (frame != null) unawaited(showTranscript(context, frame));
  }

  /// Run [action] once the sheet that offered it has closed.
  VoidCallback _then(VoidCallback action) => () {
    Navigator.pop(context);
    action();
  };

  List<Widget> _sessionActions() {
    final (columns, rows) = _phoneCells;
    return [
      MenuRow('Select and copy text', onTap: _then(_copy)),
      if (_link.canType && _link.frame?.wheel == true)
        MenuRow(
          _scrollApp ? 'Scroll on this phone only' : 'Scroll inside the app',
          key: const ValueKey('scroll-app'),
          detail: _scrollApp
              ? 'Stop sending swipes to the computer.'
              : 'Vertical swipes also scroll the app on the computer.',
          onTap: _then(() => setState(() => _scrollApp = !_scrollApp)),
        ),
      if (_link.controlling) ...[
        MenuRow(
          'Resize session to $thisDevice',
          key: const ValueKey('fit-to-phone'),
          detail:
              'Reflows it to $columns×$rows. Its size on the computer returns when you release control.',
          onTap: _then(() => unawaited(_link.resize(columns, rows))),
        ),
        MenuRow(
          'Release control',
          key: const ValueKey('release-control'),
          onTap: _then(() => unawaited(_toggleControl())),
        ),
      ],
    ];
  }

  void _menu() => menuSheet(context, [
    _TextSizeRow(
      size: () => _link.fontSize,
      onChanged: (size) => _setFontSize(size, fromPinch: true),
    ),
    const Divider(height: 17, thickness: 1),
    ..._sessionActions(),
  ]);

  void _moreKeys() => showMoreKeys(
    context,
    _link,
    onCompose: _compose,
    onPaste: () => unawaited(_paste()),
  );

  Widget _controlBar() {
    final control = _link.control;
    final online = _link.online;
    final pending = control?.pending == true;
    final String title, detail;
    if (!online) {
      title = _link.busy || _link.retrying ? 'Reconnecting' : 'Disconnected';
      detail = 'The screen above is the last one received.';
    } else if (_link.waitingForFrame) {
      title = 'Waiting for a screen';
      detail = 'Typing is off until the screen updates.';
    } else if (pending) {
      title = 'Waiting for approval';
      detail = 'Approve the request on the computer.';
    } else if (control?.holder != null) {
      title = 'Viewing';
      detail = '${control!.holder} controls this session.';
    } else {
      title = 'Viewing';
      detail = control?.refusal ?? 'Typing is off until you take control.';
    }
    final canAsk = pending || control?.canClaim == true;
    return Container(
      decoration: const BoxDecoration(
        border: Border(top: BorderSide(color: Shade.hairline)),
      ),
      padding: const EdgeInsets.fromLTRB(20, 10, 16, 10),
      constraints: const BoxConstraints(minHeight: 68),
      child: Row(
        children: [
          Expanded(
            child: Semantics(
              liveRegion: true,
              container: true,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(title, style: Face.title),
                  const SizedBox(height: 2),
                  Text(
                    detail,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: Face.caption,
                  ),
                ],
              ),
            ),
          ),
          const SizedBox(width: 12),
          if (!online)
            OutlinedButton(
              key: const ValueKey('reconnect'),
              onPressed: _link.busy ? null : _link.reconnect,
              child: const Text('Reconnect'),
            )
          else if (pending)
            OutlinedButton(
              key: const ValueKey('session-control'),
              onPressed: _link.busy ? null : _toggleControl,
              child: const Text('Cancel request'),
            )
          else
            FilledButton(
              key: const ValueKey('session-control'),
              onPressed: _link.busy || !canAsk ? null : _toggleControl,
              child: const Text('Take control'),
            ),
        ],
      ),
    );
  }

  Widget _headerDetail() {
    final frame = _link.frame;
    final state = agentState(_link.selected?.state);
    final Widget? mark;
    if (_link.controlling) {
      mark = Semantics(
        liveRegion: true,
        label: 'You control this session',
        excludeSemantics: true,
        child: const StateMark(
          'You control',
          Tone.live,
          key: ValueKey('you-control'),
        ),
      );
    } else if (_link.sharing) {
      mark = Semantics(
        liveRegion: true,
        label: 'Typing is shared with the computer',
        excludeSemantics: true,
        child: const StateMark(
          'Shared',
          Tone.live,
          key: ValueKey('shared-session'),
        ),
      );
    } else if (state != null) {
      mark = StateMark(
        state.label,
        state.tone,
        pulse: _link.selected?.state == AgentState.processing,
      );
    } else {
      mark = null;
    }
    return Row(
      children: [
        Flexible(
          child: DataText(
            [
              _link.host?.label ?? '',
              if (frame != null) '${frame.columns}×${frame.rows}',
            ].join(' · '),
          ),
        ),
        const SizedBox(width: 10),
        if (mark != null)
          // At the largest text sizes the state cannot push the row off the
          // screen: it shortens and leaves the label some room.
          ConstrainedBox(
            constraints: BoxConstraints(
              maxWidth: MediaQuery.sizeOf(context).width * 0.4,
            ),
            child: mark,
          ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: _link,
    builder: (context, _) {
      final controlling = _link.canType;
      final keyboardOpen = MediaQuery.viewInsetsOf(context).bottom > 0;
      return Scaffold(
        body: SafeArea(
          child: LayoutBuilder(
            // A phone on its side with the keyboard up has room for the
            // terminal and the key row only; system back still leaves.
            builder: (context, box) => _body(
              controlling: controlling,
              keyboardOpen: keyboardOpen,
              compact: box.maxHeight < 280,
            ),
          ),
        ),
      );
    },
  );

  Widget _body({
    required bool controlling,
    required bool keyboardOpen,
    required bool compact,
  }) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      if (!compact)
        ScreenHeader(
          title: _link.selected?.title ?? '',
          onBack: _link.backToSessions,
          detail: _headerDetail(),
          actions: [
            IconButton(
              key: const ValueKey('fit-width'),
              tooltip: _beforeFit == null
                  ? 'Fit the whole width'
                  : 'Restore text size',
              onPressed: _toggleFit,
              icon: GlyphIcon(
                Glyph.fit,
                color: _beforeFit == null ? null : Shade.live,
              ),
            ),
            IconButton(
              key: const ValueKey('session-menu'),
              tooltip: 'Session options',
              onPressed: _menu,
              icon: const GlyphIcon(Glyph.more),
            ),
          ],
        ),
      Activity(_link.busy),
      if (!compact)
        ProjectBar(
          _link,
          onRuns: () => unawaited(showCiRuns(context, _link)),
          // The keyboard types into the session, so it never stays up over
          // another screen.
          onBoard: () {
            _keyboard.hide();
            _link.openBoard();
          },
        ),
      if (_link.deliveryWarning != null)
        Notice(
          _link.deliveryWarning!,
          tone: Tone.attention,
          action: 'Checked',
          onAction: _link.acknowledgeDelivery,
        ),
      if (_link.error != null)
        Notice(
          _link.error!,
          action: 'Dismiss',
          onAction: () => _link.report(null),
        ),
      Expanded(
        child: LayoutBuilder(
          builder: (context, constraints) {
            // The terminal keeps a thin margin from the screen edge.
            _area = Size(
              constraints.maxWidth - 2 * _gutter,
              constraints.maxHeight,
            );
            return Stack(
              fit: StackFit.expand,
              children: [
                ValueListenableBuilder(
                  valueListenable: _link.frameView,
                  builder: (context, frame, _) => frame == null
                      ? Center(
                          child: Text(
                            _link.online
                                ? 'Opening session'
                                : 'No screen received yet',
                            style: Face.caption,
                          ),
                        )
                      : Padding(
                          padding: const EdgeInsets.symmetric(
                            horizontal: _gutter,
                          ),
                          child: SessionViewport(
                            frame: frame,
                            fontSize: _link.fontSize,
                            images: _link.images,
                            controlling: controlling,
                            offset: _link.offset,
                            onHistory: _link.scrollTo,
                            onWheel: _scrollApp ? _link.wheel : null,
                            onFontSize: (size) =>
                                _setFontSize(size, fromPinch: true),
                            onTap: controlling ? _keyboard.show : null,
                            onLongPress: _copy,
                          ),
                        ),
                ),
                // A stale screen is never passed off as a live one.
                if ((!_link.online || _link.waitingForFrame) &&
                    _link.frame != null)
                  const IgnorePointer(
                    child: ColoredBox(color: Color(0x990c0d0f)),
                  ),
                if (_hud)
                  Align(
                    alignment: const Alignment(0, -.8),
                    child: IgnorePointer(
                      child: Container(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 10,
                          vertical: 6,
                        ),
                        decoration: BoxDecoration(
                          color: Shade.raised,
                          border: Border.all(color: Shade.edge),
                          borderRadius: BorderRadius.circular(4),
                        ),
                        child: Text(
                          '${_link.fontSize.toStringAsFixed(_link.fontSize % 1 == 0 ? 0 : 1)} pt',
                          style: Face.data.copyWith(color: Shade.text),
                        ),
                      ),
                    ),
                  ),
              ],
            );
          },
        ),
      ),
      if (controlling) ...[
        ValueListenableBuilder(
          valueListenable: _composing,
          builder: (context, text, _) => text.isEmpty
              ? const SizedBox.shrink()
              : Container(
                  color: Shade.raised,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 16,
                    vertical: 8,
                  ),
                  child: Text(
                    text,
                    style: Face.data.copyWith(
                      fontSize: 14,
                      color: Shade.text,
                      decoration: TextDecoration.underline,
                    ),
                  ),
                ),
        ),
        KeyRow(
          connection: _link,
          keyboardOpen: keyboardOpen,
          onKeyboard: keyboardOpen ? _keyboard.hide : _keyboard.show,
          onMore: _moreKeys,
        ),
      ] else
        _controlBar(),
    ],
  );
}

/// Text size as a stepper, the one setting worth a row of its own.
class _TextSizeRow extends StatefulWidget {
  const _TextSizeRow({required this.size, required this.onChanged});
  final double Function() size;
  final ValueChanged<double> onChanged;

  @override
  State<_TextSizeRow> createState() => _TextSizeRowState();
}

class _TextSizeRowState extends State<_TextSizeRow> {
  void _step(double by) {
    widget.onChanged((widget.size() + by).roundToDouble());
    setState(() {});
  }

  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.fromLTRB(20, 4, 8, 4),
    child: Row(
      children: [
        const Expanded(child: Text('Text size', style: Face.title)),
        IconButton(
          tooltip: 'Smaller text',
          onPressed: () => _step(-1),
          icon: const Text(
            'A',
            style: TextStyle(fontSize: 13, color: Shade.dim),
          ),
        ),
        SizedBox(
          width: 52,
          child: Text(
            '${widget.size().toStringAsFixed(widget.size() % 1 == 0 ? 0 : 1)} pt',
            textAlign: TextAlign.center,
            style: Face.data.copyWith(color: Shade.text),
          ),
        ),
        IconButton(
          tooltip: 'Larger text',
          onPressed: () => _step(1),
          icon: const Text(
            'A',
            style: TextStyle(fontSize: 20, color: Shade.dim),
          ),
        ),
      ],
    ),
  );
}
