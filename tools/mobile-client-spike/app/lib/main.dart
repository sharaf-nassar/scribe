import 'dart:async';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';

import 'src/rust/api/simple.dart';
import 'src/rust/frb_generated.dart';
import 'terminal_view.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  runApp(const ProbeApp());
}

class ProbeApp extends StatelessWidget {
  const ProbeApp({super.key});

  @override
  Widget build(BuildContext context) => MaterialApp(
    title: 'Scribe mobile probe',
    debugShowCheckedModeBanner: false,
    theme: ThemeData(
      colorScheme: const ColorScheme.dark(
        surface: Color(0xff101216),
        primary: Color(0xff9dcdb6),
        onSurface: Color(0xffe6e8ed),
      ),
      scaffoldBackgroundColor: const Color(0xff101216),
      outlinedButtonTheme: OutlinedButtonThemeData(
        style: OutlinedButton.styleFrom(
          minimumSize: const Size(48, 48),
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(4)),
        ),
      ),
    ),
    home: const _ProbeScreen(),
  );
}

class _ProbeScreen extends StatefulWidget {
  const _ProbeScreen();

  @override
  State<_ProbeScreen> createState() => _ProbeScreenState();
}

class _ProbeScreenState extends State<_ProbeScreen> {
  final _input = TextEditingController();
  TerminalProbe? _terminal;
  ProbeFrame? _frame;
  ProbeImage? _placement;
  ui.Image? _image;
  List<String>? _report;
  bool _busy = false;
  String? _error;
  String _status = 'Loading native terminal';

  @override
  void initState() {
    super.initState();
    unawaited(_run(_load));
  }

  Future<void> _load() async {
    final terminal = await TerminalProbe.newInstance();
    if (!mounted) {
      terminal.dispose();
      return;
    }
    _terminal?.dispose();
    _terminal = terminal;
    final frame = await terminal.frame();
    final placement = await canonicalImage();
    final decoded = Completer<ui.Image>();
    ui.decodeImageFromPixels(
      placement.rgba,
      placement.width,
      placement.height,
      ui.PixelFormat.rgba8888,
      decoded.complete,
    );
    final image = await decoded.future;
    if (!mounted) {
      image.dispose();
      return;
    }
    _image?.dispose();
    setState(() {
      _frame = frame;
      _placement = placement;
      _image = image;
      _report = null;
      _status = 'Local fixture. No host connected.';
    });
  }

  Future<void> _run(Future<void> Function() action) async {
    if (_busy || !mounted) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await action();
    } on ProbeFailure catch (error) {
      if (mounted) {
        setState(() {
          _error = error.message;
        });
      }
    } finally {
      if (mounted) {
        setState(() {
          _busy = false;
        });
      }
    }
  }

  Future<void> _commit() async {
    if (_busy || _terminal == null || _input.text.isEmpty) return;
    if (_input.value.composing.isValid && !_input.value.composing.isCollapsed) {
      setState(() {
        _status = 'Finish composing text before committing.';
      });
      return;
    }
    final text = _input.text;
    await _run(() async {
      final frame = await _terminal!.commitText(text: text);
      if (!mounted) return;
      _input.clear();
      setState(() {
        _frame = frame;
        _status = 'Text committed once to the local parser.';
      });
    });
  }

  Future<void> _replay() async {
    await _run(() async {
      final frame = await _terminal!.replay();
      if (mounted) {
        setState(() {
          _frame = frame;
          _status = 'Visible state replayed. Known fidelity gaps remain.';
        });
      }
    });
  }

  Future<void> _checkFidelity() async {
    await _run(() async {
      final report = await replayFidelity();
      if (mounted) {
        setState(() {
          _report = report;
        });
      }
    });
  }

  @override
  void dispose() {
    _input.dispose();
    _terminal?.dispose();
    _image?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final frame = _frame;
    return Scaffold(
      appBar: AppBar(title: const Text('Scribe mobile probe')),
      body: SafeArea(
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16),
          child: SingleChildScrollView(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Text(
                  _error ?? _status,
                  style: TextStyle(
                    color: _error == null
                        ? const Color(0xffaab4bf)
                        : const Color(0xffffa59c),
                  ),
                ),
                const SizedBox(height: 12),
                Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  children: [
                    OutlinedButton(
                      onPressed: _busy ? null : () => _run(_load),
                      child: const Text('Reset'),
                    ),
                    OutlinedButton(
                      onPressed: _busy || frame == null ? null : _replay,
                      child: const Text('Replay'),
                    ),
                    OutlinedButton(
                      onPressed: _busy ? null : _checkFidelity,
                      child: const Text('Check fidelity'),
                    ),
                  ],
                ),
                const SizedBox(height: 16),
                if (frame == null)
                  const SizedBox(
                    height: 288,
                    child: Center(child: Text('Loading Rust terminal…')),
                  )
                else
                  TerminalViewport(
                    frame: frame,
                    image: _image,
                    placement: _placement,
                  ),
                if (_report != null)
                  ConstrainedBox(
                    constraints: const BoxConstraints(maxHeight: 156),
                    child: SingleChildScrollView(
                      child: SelectableText(_report!.join('\n')),
                    ),
                  ),
                const Divider(height: 24),
                TextField(
                  key: const ValueKey('ime-input'),
                  controller: _input,
                  enabled: !_busy,
                  maxLength: 4096,
                  autocorrect: false,
                  enableSuggestions: false,
                  smartDashesType: SmartDashesType.disabled,
                  smartQuotesType: SmartQuotesType.disabled,
                  textInputAction: TextInputAction.done,
                  onSubmitted: (_) => _commit(),
                  decoration: const InputDecoration(
                    labelText: 'Compose text locally',
                    helperText:
                        'No shell or network. Composition stays in this field.',
                    counterText: '',
                  ),
                ),
                const SizedBox(height: 8),
                OutlinedButton(
                  key: const ValueKey('commit-text'),
                  onPressed: _busy ? null : _commit,
                  child: Text(_busy ? 'Working…' : 'Commit text'),
                ),
                const SizedBox(height: 12),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
