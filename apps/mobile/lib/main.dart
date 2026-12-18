import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';

import 'connection.dart';
import 'hosts_screen.dart';
import 'notices.dart';
import 'sessions_screen.dart';
import 'src/rust/frb_generated.dart';
import 'terminal_screen.dart';
import 'theme.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  LicenseRegistry.addLicense(bundledLicenses);
  unawaited(SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge));
  runApp(const ScribeApp());
}

/// Three screens, one below the other: computers, one computer's sessions,
/// one session. The stack follows the connection, so a session that ends or
/// a host that is left takes its screen with it.
class ScribeApp extends StatefulWidget {
  const ScribeApp({super.key, this.connection});

  /// A connection to show instead of a fresh one; tests supply a staged one.
  final Connection? connection;

  @override
  State<ScribeApp> createState() => _ScribeAppState();
}

class _ScribeAppState extends State<ScribeApp> {
  static const _levels = ['/', 'sessions', 'terminal'];
  final _navigator = GlobalKey<NavigatorState>();
  late final Connection _link;
  int _depth = 0;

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
    if (widget.connection == null) {
      unawaited(_link.load());
    } else {
      WidgetsBinding.instance.addPostFrameCallback((_) => _follow());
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
    final want = _link.host == null
        ? 0
        : _link.selected == null
        ? 1
        : 2;
    while (_depth < want) {
      final level = ++_depth;
      unawaited(
        navigator
            .push(
              MaterialPageRoute<void>(
                settings: RouteSettings(name: _levels[level]),
                builder: (context) =>
                    level == 1 ? SessionsScreen(_link) : TerminalScreen(_link),
              ),
            )
            .then((_) {
              // Still counted, so the user went back; the connection follows.
              if (_depth < level) return;
              _depth = level - 1;
              if (level == 2) {
                unawaited(_link.backToSessions());
              } else {
                _link.leaveHost();
              }
            }),
      );
    }
    if (_depth > want) {
      _depth = want;
      navigator.popUntil((route) => route.settings.name == _levels[want]);
    }
  }

  @override
  void dispose() {
    _link.removeListener(_follow);
    if (widget.connection == null) _link.dispose();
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
      home: HostsScreen(_link),
    ),
  );
}
