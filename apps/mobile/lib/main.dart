import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';

import 'board_screen.dart';
import 'connection.dart';
import 'hosts_screen.dart';
import 'notices.dart';
import 'src/rust/frb_generated.dart';
import 'terminal_screen.dart';
import 'theme.dart';
import 'update.dart';
import 'windows_screen.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  LicenseRegistry.addLicense(bundledLicenses);
  unawaited(SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge));
  runApp(const ScribeApp());
}

/// Screens one below the other: computers, one computer's windows, one
/// session, and that session's board. The stack follows the connection, so
/// a session that ends or a host that is left takes its screens with it.
class ScribeApp extends StatefulWidget {
  const ScribeApp({super.key, this.connection, this.updater});

  /// A connection to show instead of a fresh one; tests supply a staged one.
  final Connection? connection;

  /// An updater to show instead of a fresh one; tests supply a staged one.
  final Updater? updater;

  @override
  State<ScribeApp> createState() => _ScribeAppState();
}

class _ScribeAppState extends State<ScribeApp> {
  final _navigator = GlobalKey<NavigatorState>();
  late final Connection _link;
  late final Updater _updater;
  // The screens above the first one, bottom to top, each with its route.
  final _stack = <(String, Route<void>)>[];

  @override
  void initState() {
    super.initState();
    _link = widget.connection ?? Connection();
    _link.confirmHost = (host, fingerprint) {
      final context = _navigator.currentContext;
      return context == null
          ? Future.value(false)
          : confirmHostSheet(context, host, fingerprint);
    };
    _link.addListener(_follow);
    _updater = widget.updater ?? Updater();
    if (widget.updater == null) unawaited(_updater.load());
    if (widget.connection == null) {
      unawaited(_link.load());
    } else {
      WidgetsBinding.instance.addPostFrameCallback((_) => _follow());
    }
  }

  /// The screen the user left by going back, undone in the connection.
  void _left(String screen) {
    switch (screen) {
      case 'board':
        _link.closeBoard();
      case 'terminal':
        unawaited(_link.backToSessions());
      default:
        _link.leaveHost();
    }
  }

  void _follow() {
    final navigator = _navigator.currentState;
    if (navigator == null) return;
    // A change reported while widgets are building waits for the frame to end.
    if (SchedulerBinding.instance.schedulerPhase ==
        SchedulerPhase.persistentCallbacks) {
      SchedulerBinding.instance.addPostFrameCallback((_) => _follow());
      return;
    }
    final want = [
      if (_link.host != null) 'windows',
      if (_link.host != null && _link.selected != null) 'terminal',
      if (_link.host != null && _link.selected != null && _link.boardOpen)
        'board',
    ];
    var shared = 0;
    while (shared < want.length &&
        shared < _stack.length &&
        want[shared] == _stack[shared].$1) {
      shared++;
    }
    if (_stack.length > shared) {
      final keep = shared == 0 ? '/' : _stack[shared - 1].$1;
      _stack.length = shared;
      navigator.popUntil((route) => route.settings.name == keep);
    }
    for (final screen in want.skip(shared)) {
      final route = MaterialPageRoute<void>(
        settings: RouteSettings(name: screen),
        builder: (context) => switch (screen) {
          'windows' => WindowsScreen(_link),
          'board' => BoardScreen(_link),
          _ => TerminalScreen(_link),
        },
      );
      _stack.add((screen, route));
      unawaited(
        navigator.push(route).then((_) {
          // Still on top of the count, so the user went back; the
          // connection follows.
          if (_stack.isEmpty || !identical(_stack.last.$2, route)) return;
          _stack.removeLast();
          _left(screen);
        }),
      );
    }
  }

  @override
  void dispose() {
    _link.removeListener(_follow);
    if (widget.connection == null) _link.dispose();
    if (widget.updater == null) _updater.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => AnnotatedRegion<SystemUiOverlayStyle>(
    value: systemBars,
    child: MaterialApp(
      title: 'Scribe',
      debugShowCheckedModeBanner: false,
      navigatorKey: _navigator,
      theme: scribeTheme,
      home: HostsScreen(_link, _updater),
    ),
  );
}
