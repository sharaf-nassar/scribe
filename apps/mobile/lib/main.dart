import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'keys.dart';
import 'notices.dart';
import 'src/rust/api/simple.dart';
import 'src/rust/frb_generated.dart';
import 'storage.dart';
import 'terminal_view.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  LicenseRegistry.addLicense(bundledLicenses);
  runApp(const ScribeApp());
}

class ScribeApp extends StatelessWidget {
  const ScribeApp({super.key});
  @override
  Widget build(BuildContext context) => MaterialApp(
    title: 'Scribe',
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
    home: const HostScreen(),
  );
}

class HostScreen extends StatefulWidget {
  const HostScreen({super.key});
  @override
  State<HostScreen> createState() => _HostScreenState();
}

class _HostScreenState extends State<HostScreen> with WidgetsBindingObserver {
  final _saved = SavedState();
  final _address = TextEditingController();
  final _port = TextEditingController(text: '46062');
  final _filter = TextEditingController();
  final _draft = TextEditingController();
  ControlState? _control;
  bool _hideDraft = false;
  bool _sendingInput = false;
  // Key strokes waiting for the link, sent strictly in order.
  final _strokes = <Stroke>[];
  bool _draining = false;
  Future<void> _drained = Future.value();
  // Latched Ctrl/Alt bits, applied to the next stroke only.
  int _mods = 0;
  String? _deliveryWarning;
  bool _tailnet = false;
  // Hosts the last local-network search found; null before any search.
  List<({String name, SavedHost host})>? _found;
  bool _busy = false;
  bool _storageReady = false;
  bool _foreground = true;
  bool _polling = false;
  bool _forceFrame = true;
  int _generation = 0;
  int _offset = 0;
  int _retries = 0;
  double _fontSize = 14;
  String? _error;
  String _status = 'Loading saved hosts';
  SavedHost? _host;
  SessionRow? _selected;
  List<SessionRow> _sessions = [];
  // The viewport listens to this, so a frame that changes only terminal
  // content repaints the terminal without rebuilding the rest of the screen.
  final _frameView = ValueNotifier<DisplayFrame?>(null);
  DisplayFrame? get _frame => _frameView.value;
  set _frame(DisplayFrame? value) => _frameView.value = value;
  SceneImages? _images;
  Dial? _dial;
  RemoteSession? _remote;
  Timer? _timer;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    FocusManager.instance.addEarlyKeyEventHandler(_onKey);
    unawaited(_load());
  }

  Future<void> _load() async {
    try {
      await _saved.load();
      if (mounted) {
        setState(() {
          _storageReady = true;
          _status = 'Choose a host';
        });
      }
    } on PlatformException catch (error) {
      if (mounted) {
        setState(() {
          _error = error.message;
        });
      }
    } on FormatException catch (error) {
      if (mounted) {
        setState(() {
          _error = error.message;
        });
      }
    } on MissingPluginException {
      if (mounted) {
        setState(() {
          _error =
              'Secure device storage is not implemented on this platform yet.';
        });
      }
    }
  }

  void _cancelConnection() {
    if (_sendingInput || _draining) {
      _deliveryWarning =
          'Input delivery to ${_selected?.title ?? 'the previous session'} is unconfirmed. Inspect that session before sending again.';
    }
    _sendingInput = false;
    _strokes.clear();
    _mods = 0;
    _generation++;
    _timer?.cancel();
    _dial?.cancel();
    _dial?.dispose();
    _dial = null;
    _remote?.close();
    _remote?.dispose();
    _remote = null;
    _polling = false;
    _busy = false;
    _control = null;
    _draft.clear();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.hidden ||
        state == AppLifecycleState.paused ||
        state == AppLifecycleState.detached) {
      _foreground = false;
      _cancelConnection();
      if (mounted) {
        setState(() {
          _status = 'Disconnected while in background';
        });
      }
    } else if (state == AppLifecycleState.resumed) {
      final wasBackground = !_foreground;
      _foreground = true;
      if (wasBackground && _host != null && _storageReady) {
        unawaited(_connect(_host!, resume: true));
      }
    }
  }

  Future<Credential> _credential() async {
    if (_saved.credential != null) return _saved.credential!;
    final credential = await newCredential();
    _saved.credential = credential;
    var stored = false;
    try {
      await _saved.save();
      stored = true;
    } finally {
      if (!stored) _saved.credential = null;
    }
    return credential;
  }

  Future<void> _connect(SavedHost host, {bool resume = false}) async {
    if (!_storageReady || !_foreground) return;
    final selected = resume ? _selected : null;
    _cancelConnection();
    final generation = _generation;
    setState(() {
      _busy = true;
      _error = null;
      _host = host;
      _selected = selected;
      _status = 'Connecting to ${host.address}';
      if (!resume) {
        _frame = null;
        _images?.dispose();
        _images = null;
        _sessions = [];
        _offset = 0;
        _retries = 0;
      }
    });
    try {
      if (host.tailnet &&
          await platform.invokeMethod<bool>('vpnActive') != true) {
        throw PlatformException(
          code: 'vpn',
          message: 'Enable Tailscale and include Scribe in its VPN routing.',
        );
      }
      final credential = host.tailnet ? null : await _credential();
      if (!mounted || generation != _generation || !_foreground) return;
      final dial = Dial();
      _dial = dial;
      setState(() {
        _status = host.tailnet
            ? 'Authenticating with host'
            : 'Authenticating; approve this device on the host if prompted';
      });
      final remote = await dial.connect(
        options: ConnectionOptions(
          host: host.address,
          port: host.port,
          tailnet: host.tailnet,
          credential: credential,
          fingerprint: host.pin,
        ),
      );
      if (!mounted || generation != _generation || !_foreground) {
        remote.close();
        remote.dispose();
        return;
      }
      _remote = remote;
      final sessions = await remote.sessions();
      if (!mounted || generation != _generation) return;
      await _saved.remember(host);
      if (!mounted || generation != _generation) return;
      setState(() {
        _sessions = sessions;
        _status = 'Connected to ${host.address}';
        _busy = false;
      });
      if (selected != null) {
        final matching = sessions.where((session) => session.id == selected.id);
        if (matching.isEmpty) {
          setState(() {
            _selected = null;
            _frame = null;
            _images?.dispose();
            _images = null;
            _error = 'The previous session ended. Choose another session.';
          });
        } else {
          await _open(matching.first);
        }
      }
    } on Failure catch (error) {
      if (!mounted || generation != _generation) return;
      _remote?.close();
      _remote?.dispose();
      _remote = null;
      if (error.code == 'verify_host' && error.fingerprint != null) {
        setState(() {
          _busy = false;
          _status = 'Verify host identity';
        });
        final trusted = await _verify(host, error.fingerprint!);
        if (mounted && generation == _generation && trusted && _foreground) {
          await _connect(host.withPin(error.fingerprint!), resume: resume);
        }
      } else {
        setState(() {
          _error = error.message;
          _status = 'Disconnected';
        });
        if (resume) _retry(error.code);
      }
    } on PlatformException catch (error) {
      if (mounted && generation == _generation) {
        _remote?.close();
        _remote?.dispose();
        _remote = null;
        setState(() {
          _error = error.message;
          _status = 'Connection unavailable';
        });
      }
    } on FormatException catch (error) {
      if (mounted && generation == _generation) {
        _remote?.close();
        _remote?.dispose();
        _remote = null;
        setState(() {
          _error = error.message;
        });
      }
    } finally {
      if (mounted && generation == _generation) {
        _dial?.dispose();
        _dial = null;
        setState(() {
          _busy = false;
        });
      }
    }
  }

  Future<bool> _verify(SavedHost host, String fingerprint) async =>
      await showDialog<bool>(
        context: context,
        barrierDismissible: false,
        builder: (context) => AlertDialog(
          title: const Text('Verify this Scribe host'),
          content: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  'Compare this full fingerprint with Remote settings on ${host.address}. Do not approve an unexpected identity.',
                ),
                const SizedBox(height: 16),
                SelectableText(
                  fingerprint,
                  style: const TextStyle(fontFamily: 'JetBrainsMono'),
                ),
              ],
            ),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context, false),
              child: const Text('Cancel'),
            ),
            TextButton(
              onPressed: () => Navigator.pop(context, true),
              child: const Text('Fingerprint matches'),
            ),
          ],
        ),
      ) ??
      false;

  Future<void> _open(SessionRow session) async {
    final remote = _remote;
    if (remote == null || _busy) return;
    final generation = _generation;
    forgetLayouts();
    setState(() {
      _busy = true;
      _selected = session;
      _frame = null;
      _images?.dispose();
      _images = null;
      _offset = 0;
      _error = null;
      _status = 'Attaching as viewer';
    });
    try {
      await remote.attach(sessionId: session.id);
      if (mounted && generation == _generation) {
        setState(() {
          _busy = false;
        });
        await _poll(generation);
      }
    } on Failure catch (error) {
      if (mounted && generation == _generation) {
        _cancelConnection();
        setState(() {
          _error = error.message;
          _status = 'Session unavailable; disconnected';
        });
        _retry(error.code);
      }
    }
  }

  Future<void> _poll(int generation) async {
    final remote = _remote;
    if (_polling ||
        remote == null ||
        !_foreground ||
        generation != _generation) {
      return;
    }
    _polling = true;
    try {
      final frame = await remote.frame(
        historyOffset: _offset,
        force: _forceFrame,
        knownRevision: _images?.revision,
        knownKeys: _images?.keys ?? const [],
      );
      if (!mounted || generation != _generation) return;
      _forceFrame = false;
      _retries = 0;
      if (frame != null) {
        final scene = frame.scene;
        // Each image is decoded once per revision; later frames reuse the
        // retained textures and carry only images not held yet.
        if (scene != null) {
          await (_images ??= SceneImages()).add(scene);
          if (!mounted || generation != _generation) return;
        }
        final lostControl = _control?.yours == true && !frame.control.yours;
        final status = _controlStatus(frame.control);
        final chrome =
            _frame == null ||
            lostControl ||
            _control != frame.control ||
            _status != status ||
            (scene == null && _images != null);
        void apply() {
          if (scene == null) {
            _images?.dispose();
            _images = null;
          }
          _frame = frame;
          if (lostControl) {
            _draft.clear();
            _strokes.clear();
            _mods = 0;
            _error = 'Control ended. Take control again when ready.';
          }
          _control = frame.control;
          _status = status;
        }

        // Only a change the surrounding controls show rebuilds the screen.
        if (chrome) {
          setState(apply);
        } else {
          apply();
        }
      }
      _timer = Timer(
        const Duration(milliseconds: 50),
        () => unawaited(_poll(generation)),
      );
    } on Failure catch (error) {
      if (!mounted || generation != _generation) return;
      _cancelConnection();
      setState(() {
        _error = error.message;
        _status = 'Disconnected; last frame is stale';
      });
      _retry(error.code);
    } finally {
      if (generation == _generation) _polling = false;
    }
  }

  static String _controlStatus(ControlState control) {
    if (control.yours) return 'You control this session';
    if (control.pending) return 'Waiting for approval on the desktop';
    return 'Viewing only';
  }

  Future<bool> _operate(
    Future<ControlState?> Function(RemoteSession remote) operation, {
    bool sendsInput = false,
  }) async {
    // An explicit send keeps its place behind key strokes already queued.
    if (sendsInput) await _drained;
    final remote = _remote;
    if (remote == null || _busy || !_foreground) return false;
    _timer?.cancel();
    // Ignore an older viewport completing after this control operation.
    final generation = ++_generation;
    _forceFrame = true;
    _polling = false;
    setState(() {
      _busy = true;
      _sendingInput = sendsInput;
      _error = null;
    });
    try {
      final control = await operation(remote);
      if (!mounted || generation != _generation) return false;
      if (control != null) {
        setState(() {
          _control = control;
          _status = _controlStatus(control);
          if (!control.yours) _draft.clear();
        });
      }
      return true;
    } on Failure catch (error) {
      if (!mounted || generation != _generation) return false;
      _operationFailed(error);
      return false;
    } finally {
      if (mounted && generation == _generation) {
        setState(() {
          _busy = false;
          _sendingInput = false;
        });
        unawaited(_poll(generation));
      }
    }
  }

  Future<void> _sendText({required bool submit}) async {
    if (_control?.yours != true) return;
    final value = _draft.value;
    if (value.composing.isValid && !value.composing.isCollapsed) {
      setState(() {
        _error = 'Finish composing text before sending.';
      });
      return;
    }
    if (value.text.isEmpty && !submit) return;
    final sent = await _operate((remote) async {
      await remote.sendText(text: value.text, submit: submit);
      return null;
    }, sendsInput: true);
    if (sent && mounted && _draft.text == value.text) _draft.clear();
  }

  void _operationFailed(Failure error) {
    if (error.code == 'input_uncertain' ||
        {'connection', 'timeout', 'closed'}.contains(error.code)) {
      _cancelConnection();
    }
    setState(() {
      _error = error.code == 'input_uncertain' ? null : error.message;
      if (_remote == null) {
        _status = 'Disconnected; check the session before retrying';
      }
    });
  }

  /// Hardware keys type straight into the controlled session while the draft
  /// is empty; a non-empty draft keeps them for local editing.
  KeyEventResult _onKey(KeyEvent event) {
    final keyboard = HardwareKeyboard.instance;
    if (event is KeyUpEvent ||
        _busy ||
        _remote == null ||
        _control?.yours != true ||
        _draft.text.isNotEmpty ||
        keyboard.isMetaPressed ||
        // A dialog or sheet on top keeps the keyboard for itself.
        ModalRoute.of(context)?.isCurrent != true) {
      return KeyEventResult.ignored;
    }
    final held =
        _mods |
        (keyboard.isShiftPressed ? modShift : 0) |
        (keyboard.isAltPressed ? modAlt : 0) |
        (keyboard.isControlPressed ? modControl : 0);
    final stroke = terminalStroke(event.logicalKey, event.character, held);
    if (stroke == null) return KeyEventResult.ignored;
    // A held key repeats only as fast as the link delivers it.
    if (event is! KeyRepeatEvent || _strokes.isEmpty) _enqueue(stroke);
    return KeyEventResult.handled;
  }

  void _enqueue(Stroke stroke) {
    if (_control?.yours != true) return;
    if (_mods != 0) {
      setState(() {
        _mods = 0;
      });
    }
    if (_strokes.length < 256) _strokes.add(stroke);
    if (!_draining) _drained = _drain();
  }

  Future<void> _drain() async {
    _draining = true;
    try {
      while (_strokes.isNotEmpty) {
        final remote = _remote;
        if (remote == null || _control?.yours != true) break;
        final first = _strokes.removeAt(0);
        var text = first.key;
        // Consecutive typed characters travel as one write.
        while (first.literal && _strokes.isNotEmpty && _strokes.first.literal) {
          text += _strokes.removeAt(0).key;
        }
        try {
          if (first.literal) {
            await remote.sendText(text: text, submit: false);
          } else {
            await remote.sendKey(name: first.key, modifiers: first.modifiers);
          }
          // Read the echo now instead of waiting out the poll timer.
          if (identical(remote, _remote)) {
            _timer?.cancel();
            unawaited(_poll(_generation));
          }
        } on Failure catch (error) {
          // Later strokes are never sent after one whose delivery failed.
          if (mounted && identical(remote, _remote)) _operationFailed(error);
          break;
        }
      }
    } finally {
      _strokes.clear();
      _draining = false;
    }
  }

  /// Reads the clipboard only on this tap and sends nothing until confirmed.
  Future<void> _paste() async {
    final text = (await Clipboard.getData(Clipboard.kTextPlain))?.text ?? '';
    if (!mounted || _control?.yours != true) return;
    final plain = text.runes.every(
      (rune) =>
          {9, 10, 13}.contains(rune) ||
          (rune >= 0x20 && (rune < 0x7f || rune >= 0xa0)),
    );
    if (text.isEmpty || !plain || utf8.encode(text).length > 4000) {
      setState(() {
        _error = text.isEmpty
            ? 'The clipboard has no text.'
            : 'Paste supports up to 4000 bytes of plain text.';
      });
      return;
    }
    final lines = '\n'.allMatches(text).length + 1;
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Paste into this session?'),
        content: SingleChildScrollView(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              if (lines > 1)
                Padding(
                  padding: const EdgeInsets.only(bottom: 12),
                  child: Text(
                    '$lines lines. Line breaks can run commands as they arrive.',
                  ),
                ),
              Text(text, style: SessionViewport.styleFor(13)),
            ],
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('Cancel'),
          ),
          TextButton(
            key: const ValueKey('confirm-paste'),
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Paste'),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;
    await _operate((remote) async {
      await remote.sendPaste(text: text);
      return null;
    }, sendsInput: true);
  }

  /// A latched modifier turns the next character typed into an empty draft
  /// into one key stroke instead of draft text.
  void _draftChanged(String text) {
    final composing = _draft.value.composing;
    if (_mods == 0 ||
        text.runes.length != 1 ||
        (composing.isValid && !composing.isCollapsed)) {
      return;
    }
    final modifiers = _mods;
    _draft.clear();
    _enqueue((key: text, modifiers: modifiers, literal: false));
  }

  void _retry(String code) {
    if (!_foreground ||
        _host == null ||
        _retries >= 5 ||
        !{'connection', 'timeout', 'closed'}.contains(code)) {
      return;
    }
    final delay = Duration(milliseconds: 500 * (1 << _retries++));
    _timer = Timer(delay, () {
      if (mounted && _foreground) unawaited(_connect(_host!, resume: true));
    });
  }

  Future<void> _backToSessions() async {
    _timer?.cancel();
    final host = _host;
    _selected = null;
    if (host != null) await _connect(host);
  }

  void _leaveHost() {
    _cancelConnection();
    forgetLayouts();
    setState(() {
      _host = null;
      _selected = null;
      _frame = null;
      _images?.dispose();
      _images = null;
      _sessions = [];
      _error = null;
      _status = 'Choose a host';
    });
  }

  /// An explicit search of the local network. The advert only supplies an
  /// address; connecting still verifies the host's real fingerprint.
  Future<void> _discover() async {
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final found = await platform.invokeListMethod<Map<Object?, Object?>>(
        'discoverHosts',
      );
      if (!mounted) return;
      setState(() {
        _found = [
          for (final item in found ?? const [])
            // Adverts are untrusted: keep only well-formed endpoints.
            if (item
                case {
                  'name': final String name,
                  'address': final String address,
                  'port': final int port,
                }
                when address.isNotEmpty &&
                    address.length <= 253 &&
                    port > 0 &&
                    port < 65536)
              (
                name: name,
                host: SavedHost(address: address, port: port, tailnet: false),
              ),
        ];
      });
    } on PlatformException catch (error) {
      if (mounted) {
        setState(() {
          _error = error.message;
        });
      }
    } on MissingPluginException {
      if (mounted) {
        setState(() {
          _error = 'Local network search is not available on this platform.';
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

  /// Connect to an address, reusing a saved host's pin when one matches.
  Future<void> _connectTo(SavedHost candidate) {
    final saved = _saved.hosts.where((item) => item.key == candidate.key);
    return _connect(saved.isEmpty ? candidate : saved.first);
  }

  Future<void> _manualConnect() async {
    final port = int.tryParse(_port.text);
    final host = _address.text.trim();
    if (host.isEmpty || port == null || port < 1 || port > 65535) {
      setState(() {
        _error = 'Enter a hostname or IP address and a port from 1 to 65535.';
      });
      return;
    }
    await _connectTo(SavedHost(address: host, port: port, tailnet: _tailnet));
  }

  Future<void> _forget(SavedHost host) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Forget this host?'),
        content: Text(
          'Remove ${host.label} and its saved fingerprint. Connecting again will require verifying the host identity.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('Cancel'),
          ),
          TextButton(
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Forget host'),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;
    try {
      await _saved.forget(host);
      if (mounted) setState(() {});
    } on PlatformException catch (error) {
      if (mounted) {
        setState(() {
          _error = error.message;
        });
      }
    }
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    FocusManager.instance.removeEarlyKeyEventHandler(_onKey);
    _cancelConnection();
    _images?.dispose();
    _images = null;
    _address.dispose();
    _port.dispose();
    _filter.dispose();
    _draft.dispose();
    _frameView.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => PopScope(
    canPop: _host == null,
    onPopInvokedWithResult: (didPop, _) {
      if (!didPop) {
        if (_selected != null) {
          unawaited(_backToSessions());
        } else {
          _leaveHost();
        }
      }
    },
    child: Scaffold(
      appBar: AppBar(
        title: Text(
          _selected?.title ?? _host?.address ?? 'Scribe',
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
        ),
        leading: _host == null
            ? null
            : IconButton(
                tooltip: 'Back',
                icon: const Icon(Icons.arrow_back),
                onPressed: () {
                  if (_selected != null) {
                    unawaited(_backToSessions());
                  } else {
                    _leaveHost();
                  }
                },
              ),
        actions: [
          if (_host != null)
            IconButton(
              tooltip: 'Disconnect',
              onPressed: _leaveHost,
              icon: const Icon(Icons.close),
            ),
        ],
      ),
      body: SafeArea(
        child: LayoutBuilder(
          builder: (context, constraints) => SingleChildScrollView(
            child: SizedBox(
              height: constraints.maxHeight.clamp(520, double.infinity),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 16,
                      vertical: 8,
                    ),
                    child: Semantics(liveRegion: true, child: Text(_status)),
                  ),
                  if (_deliveryWarning != null)
                    Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 16),
                      child: Row(
                        children: [
                          Expanded(
                            child: Semantics(
                              liveRegion: true,
                              child: Text(
                                _deliveryWarning!,
                                style: const TextStyle(
                                  color: Color(0xffffa59c),
                                ),
                              ),
                            ),
                          ),
                          IconButton(
                            tooltip: 'I checked the session',
                            onPressed: () => setState(() {
                              _deliveryWarning = null;
                            }),
                            icon: const Icon(Icons.check),
                          ),
                        ],
                      ),
                    ),
                  if (_error != null)
                    Padding(
                      padding: const EdgeInsets.all(16),
                      child: Semantics(
                        liveRegion: true,
                        child: Text(
                          _error!,
                          style: const TextStyle(color: Color(0xffffa59c)),
                        ),
                      ),
                    ),
                  if (_busy) const LinearProgressIndicator(),
                  Expanded(
                    child: _host == null
                        ? _hosts()
                        : _selected == null
                        ? _catalog()
                        : _terminal(),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    ),
  );

  Widget _hosts() => ListView(
    padding: const EdgeInsets.all(16),
    children: [
      for (final host in _saved.hosts)
        ListTile(
          contentPadding: EdgeInsets.zero,
          title: Text(host.label),
          subtitle: Text(host.tailnet ? 'Tailscale' : 'Local network'),
          trailing: IconButton(
            tooltip: 'Forget host',
            onPressed: _busy ? null : () => _forget(host),
            icon: const Icon(Icons.delete_outline),
          ),
          onTap: _busy ? null : () => _connect(host),
        ),
      if (_saved.hosts.isNotEmpty) const Divider(height: 32),
      const Text(
        'Connect to a Scribe host',
        style: TextStyle(fontSize: 20, fontWeight: FontWeight.w600),
      ),
      const SizedBox(height: 8),
      const Text(
        'Use the existing Remote settings on your computer. No cloud account or extra server is needed.',
      ),
      const SizedBox(height: 24),
      DropdownButtonFormField<bool>(
        initialValue: _tailnet,
        decoration: const InputDecoration(labelText: 'Connection method'),
        items: const [
          DropdownMenuItem(value: false, child: Text('Local network')),
          DropdownMenuItem(value: true, child: Text('Tailscale')),
        ],
        onChanged: (value) => setState(() {
          _tailnet = value ?? false;
          _port.text = _tailnet ? '46061' : '46062';
        }),
      ),
      const SizedBox(height: 16),
      TextField(
        controller: _address,
        autocorrect: false,
        enableSuggestions: false,
        decoration: const InputDecoration(labelText: 'Hostname or IP address'),
      ),
      const SizedBox(height: 16),
      TextField(
        controller: _port,
        keyboardType: TextInputType.number,
        decoration: const InputDecoration(labelText: 'Port'),
      ),
      const SizedBox(height: 24),
      OutlinedButton(
        onPressed: _busy || !_storageReady ? null : _manualConnect,
        child: const Text('Connect'),
      ),
      const SizedBox(height: 8),
      OutlinedButton(
        key: const ValueKey('discover-hosts'),
        onPressed: _busy || !_storageReady ? null : _discover,
        child: const Text('Find hosts on this network'),
      ),
      if (_found case final found?)
        if (found.isEmpty)
          const Padding(
            padding: EdgeInsets.only(top: 12),
            child: Text(
              'No Scribe hosts found. Check that local network access is on in the computer\'s Remote settings and that both devices share a network.',
            ),
          )
        else
          for (final item in found)
            ListTile(
              contentPadding: EdgeInsets.zero,
              title: Text(
                item.name,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
              subtitle: Text(item.host.label),
              trailing: const Icon(Icons.chevron_right),
              onTap: _busy ? null : () => _connectTo(item.host),
            ),
      const SizedBox(height: 8),
      TextButton(
        onPressed: () => showLicensePage(
          context: context,
          applicationName: 'Scribe',
          applicationLegalese: 'Scribe is licensed under GPL-3.0-or-later.',
        ),
        child: const Text('Open-source licenses'),
      ),
      const SizedBox(height: 12),
      const Text('Development build. Not for distribution.'),
    ],
  );

  Widget _catalog() {
    final query = _filter.text.toLowerCase();
    final rows = _sessions
        .where(
          (item) => '${item.title} ${item.workspace} ${item.cwd}'
              .toLowerCase()
              .contains(query),
        )
        .toList();
    return Column(
      children: [
        Padding(
          padding: const EdgeInsets.all(16),
          child: TextField(
            controller: _filter,
            onChanged: (_) => setState(() {}),
            decoration: const InputDecoration(labelText: 'Find a session'),
          ),
        ),
        if (!_busy && _remote == null)
          OutlinedButton(
            onPressed: () => _connect(_host!),
            child: const Text('Reconnect'),
          ),
        Expanded(
          child: rows.isEmpty
              ? Center(
                  child: Text(
                    _busy ? 'Loading sessions' : 'No matching sessions',
                  ),
                )
              : ListView.builder(
                  itemCount: rows.length,
                  itemBuilder: (context, index) {
                    final item = rows[index];
                    return ListTile(
                      key: ValueKey('session-${item.id}'),
                      title: Text(item.title),
                      subtitle: Text(
                        [
                          item.workspace,
                          item.cwd,
                          item.state,
                          item.id.length >= 8
                              ? item.id.substring(0, 8)
                              : item.id,
                        ].whereType<String>().join('\n'),
                      ),
                      trailing: const Icon(Icons.chevron_right),
                      onTap: _busy ? null : () => _open(item),
                    );
                  },
                ),
        ),
      ],
    );
  }

  Widget _inputBar() => Padding(
    padding: const EdgeInsets.fromLTRB(12, 0, 12, 12),
    child: Column(
      children: [
        SingleChildScrollView(
          scrollDirection: Axis.horizontal,
          child: Row(
            children: [
              for (final key in [
                ('Esc', 'escape', 0),
                ('Tab', 'tab', 0),
                ('Ctrl+C', 'c', modControl),
                ('↑', 'up', 0),
                ('↓', 'down', 0),
                ('←', 'left', 0),
                ('→', 'right', 0),
                ('Backspace', 'backspace', 0),
              ])
                TextButton(
                  style: TextButton.styleFrom(minimumSize: const Size(48, 48)),
                  onPressed: _busy
                      ? null
                      : () => _enqueue((
                          key: key.$2,
                          modifiers: key.$3 | _mods,
                          literal: false,
                        )),
                  child: Text(
                    key.$1,
                    semanticsLabel: switch (key.$2) {
                      'escape' => 'Escape',
                      'c' => 'Control C',
                      'up' => 'Arrow up',
                      'down' => 'Arrow down',
                      'left' => 'Arrow left',
                      'right' => 'Arrow right',
                      _ => key.$1,
                    },
                  ),
                ),
              for (final mod in const [
                ('Ctrl', modControl, 'Control'),
                ('Alt', modAlt, 'Alt'),
              ])
                MergeSemantics(
                  child: Semantics(
                    toggled: _mods & mod.$2 != 0,
                    child: TextButton(
                      key: ValueKey('modifier-${mod.$1}'),
                      style: TextButton.styleFrom(
                        minimumSize: const Size(48, 48),
                        backgroundColor: _mods & mod.$2 != 0
                            ? Theme.of(context).colorScheme.primary
                            : null,
                        foregroundColor: _mods & mod.$2 != 0
                            ? Theme.of(context).colorScheme.surface
                            : null,
                      ),
                      onPressed: () => setState(() {
                        _mods ^= mod.$2;
                      }),
                      child: Text(
                        mod.$1,
                        semanticsLabel: '${mod.$3} modifier for the next key',
                      ),
                    ),
                  ),
                ),
              TextButton(
                key: const ValueKey('paste'),
                onPressed: _busy ? null : _paste,
                child: const Text('Paste'),
              ),
              TextButton(
                onPressed: _busy ? null : () => _sendText(submit: false),
                child: const Text('Type without Enter'),
              ),
            ],
          ),
        ),
        Row(
          children: [
            Expanded(
              child: TextField(
                key: const ValueKey('terminal-input'),
                controller: _draft,
                readOnly: _busy,
                obscureText: _hideDraft,
                autocorrect: false,
                enableSuggestions: false,
                enableIMEPersonalizedLearning: false,
                smartDashesType: SmartDashesType.disabled,
                smartQuotesType: SmartQuotesType.disabled,
                textInputAction: TextInputAction.send,
                autofillHints: const [],
                decoration: InputDecoration(
                  labelText: 'Text to send',
                  suffixIcon: IconButton(
                    tooltip: _hideDraft ? 'Show typed text' : 'Hide typed text',
                    onPressed: () => setState(() {
                      _hideDraft = !_hideDraft;
                    }),
                    icon: Icon(
                      _hideDraft ? Icons.visibility : Icons.visibility_off,
                    ),
                  ),
                ),
                onChanged: _draftChanged,
                onEditingComplete: () {},
                onSubmitted: (_) => _sendText(submit: true),
              ),
            ),
            const SizedBox(width: 8),
            OutlinedButton(
              key: const ValueKey('send-text'),
              onPressed: _busy ? null : () => _sendText(submit: true),
              child: const Text(
                'Send + Enter',
                semanticsLabel: 'Send and press Enter',
              ),
            ),
          ],
        ),
      ],
    ),
  );

  Size _viewportArea = Size.zero;

  /// Resize only the controlled session to the cells this phone can show at
  /// the current font size. Releasing control restores the desktop's size.
  Future<void> _fitToPhone() async {
    final cell = SessionViewport.cellFor(_fontSize);
    if (_viewportArea.isEmpty || cell.isEmpty) return;
    final columns = (_viewportArea.width / cell.width).floor().clamp(20, 400);
    final rows = (_viewportArea.height / cell.height).floor().clamp(5, 200);
    await _operate((remote) async {
      await remote.resize(columns: columns, rows: rows);
      return null;
    });
  }

  Widget _terminal() {
    final frame = _frame;
    return Column(
      children: [
        Wrap(
          spacing: 8,
          children: [
            TextButton(
              onPressed: frame == null
                  ? null
                  : () => setState(() {
                      _offset = (_offset + 20).clamp(
                        0,
                        _frame?.availableHistory ?? 0,
                      );
                    }),
              child: const Text('Older', semanticsLabel: 'Show older output'),
            ),
            TextButton(
              onPressed: () => setState(() {
                _offset = 0;
              }),
              child: const Text(
                'Live',
                semanticsLabel: 'Return to live output',
              ),
            ),
            IconButton(
              tooltip: 'Smaller text',
              onPressed: () => setState(() {
                _fontSize = (_fontSize - 1).clamp(8, 24);
              }),
              icon: const Icon(Icons.text_decrease),
            ),
            IconButton(
              tooltip: 'Larger text',
              onPressed: () => setState(() {
                _fontSize = (_fontSize + 1).clamp(8, 24);
              }),
              icon: const Icon(Icons.text_increase),
            ),
            if (_remote != null)
              TextButton(
                key: const ValueKey('session-control'),
                onPressed:
                    _busy ||
                        (_control?.yours != true &&
                            _control?.pending != true &&
                            _control?.canClaim != true)
                    ? null
                    : () => _operate(
                        (remote) =>
                            _control?.yours == true || _control?.pending == true
                            ? remote.releaseControl()
                            : remote.takeControl(),
                      ),
                child: Text(
                  _control?.yours == true
                      ? 'Release control'
                      : _control?.pending == true
                      ? 'Cancel request'
                      : 'Take control',
                ),
              ),
            if (_remote != null && _control?.yours == true)
              TextButton(
                key: const ValueKey('fit-to-phone'),
                onPressed: _busy ? null : _fitToPhone,
                child: const Text('Fit to phone'),
              ),
            if (_remote == null && !_busy)
              TextButton(
                onPressed: () => _connect(_host!, resume: true),
                child: const Text('Reconnect'),
              ),
          ],
        ),
        Expanded(
          child: LayoutBuilder(
            builder: (context, constraints) {
              _viewportArea = constraints.biggest;
              return ValueListenableBuilder(
                valueListenable: _frameView,
                builder: (context, frame, _) => frame == null
                    ? const Center(child: Text('Waiting for session state'))
                    : SessionViewport(
                        frame: frame,
                        fontSize: _fontSize,
                        images: _images,
                      ),
              );
            },
          ),
        ),
        if (_remote != null && _control?.yours == true)
          _inputBar()
        else
          Padding(
            padding: const EdgeInsets.all(12),
            child: Text(
              _control?.refusal ??
                  (_control?.holder != null
                      ? '${_control!.holder} controls this session.'
                      : 'Back disconnects without closing the session.'),
            ),
          ),
      ],
    );
  }
}
