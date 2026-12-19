import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import 'device.dart';

/// Whether this build looks for newer releases. Only an APK signed with the
/// release key can install over a released one, and only the release script
/// sets this, so a development build never offers an update it cannot take.
const updatesEnabled = bool.fromEnvironment('SCRIBE_UPDATES');

/// Where the newest release's app and its manifest are published.
const updateBase = String.fromEnvironment(
  'UPDATE_BASE',
  defaultValue:
      'https://github.com/sharaf-nassar/scribe/releases/latest/download',
);

/// No release of the app is anywhere near this; a manifest that claims more
/// is not believed.
const _maxApkBytes = 256 * 1024 * 1024;

/// The app a release carries, as its manifest describes it.
class Release {
  const Release({
    required this.version,
    required this.code,
    required this.size,
  });
  final String version;

  /// Android's version code. An update is a higher one.
  final int code;
  final int size;

  /// Read a release manifest, refusing anything not shaped like one.
  factory Release.parse(String text) {
    final Object? value;
    try {
      value = jsonDecode(text);
    } on FormatException {
      throw const FormatException('The update manifest is not readable.');
    }
    if (value is! Map<String, dynamic>) {
      throw const FormatException('The update manifest is not readable.');
    }
    final version = value['version'];
    final code = value['version_code'];
    final size = value['size'];
    if (version is! String ||
        !RegExp(r'^[0-9A-Za-z.+-]{1,32}$').hasMatch(version) ||
        code is! int ||
        code < 1 ||
        size is! int ||
        size < 1 ||
        size > _maxApkBytes) {
      throw const FormatException('The update manifest is not readable.');
    }
    return Release(version: version, code: code, size: size);
  }
}

/// Finds a newer release of the app and installs it when asked.
///
/// Android itself decides whether the file is genuine: it installs an update
/// only if the same key signed it as signed the app already here.
class Updater extends ChangeNotifier with WidgetsBindingObserver {
  Updater({this.base = updateBase, bool? enabled, this.now = DateTime.now})
    : enabled =
          enabled ??
          (updatesEnabled && defaultTargetPlatform == TargetPlatform.android);
  final String base;

  /// Whether this app looks for and installs its own updates: only a
  /// released Android build does. The App Store updates an iPhone's.
  final bool enabled;

  /// The clock, which tests move.
  final DateTime Function() now;

  /// How long a reading of the manifest stands before coming back to the
  /// app looks again. A phone keeps an app alive for days, so launch alone
  /// would leave a release unnoticed that long.
  static const recheckAfter = Duration(days: 1);

  /// When the manifest was last read, whatever it said.
  DateTime? _readAt;

  /// This app's version, once [load] has asked the platform.
  String? installed;
  int? _installedCode;

  /// A newer release than this app, when one was found.
  Release? available;

  /// Where that release's APK is: beside the manifest that described it.
  Uri? _apk;

  /// How much of the update has arrived, from 0 to 1, while it downloads.
  double? progress;

  /// The update is with Android, which closes the app to replace it.
  bool installing = false;

  /// What went wrong, or what a check that was asked for found.
  String? message;
  bool _checking = false;
  bool _disposed = false;

  bool get busy => _checking || progress != null || installing;

  void _set(VoidCallback change) {
    if (_disposed) return;
    change();
    notifyListeners();
  }

  File get _download => File('${Directory.systemTemp.path}/scribe-update.apk');

  /// Learn this app's version, then look for a newer one if this build
  /// updates itself.
  Future<void> load() async {
    try {
      final info = await device.appVersion();
      _set(() {
        installed = info.name;
        _installedCode = info.code;
      });
    } on PlatformException {
      return;
    }
    if (!enabled) return;
    // An update that installed took this process with it, file still on disk.
    if (_download.existsSync()) _download.deleteSync();
    WidgetsBinding.instance.addObserver(this);
    await check();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) unawaited(checkIfDue());
  }

  /// Look again if the last reading has gone stale. A check that failed left
  /// no reading, so the next return to the app tries again.
  Future<void> checkIfDue() async {
    final read = _readAt;
    if (read != null && now().difference(read) < recheckAfter) return;
    await check();
  }

  /// Look for a newer release. A check the user asked for says what it
  /// found; the app's own checks stay quiet unless there is an update, and
  /// leave any notice already showing alone.
  Future<void> check({bool manual = false}) async {
    final own = _installedCode;
    if (!enabled || own == null || busy) return;
    _set(() {
      _checking = true;
      if (manual) message = null;
    });
    String? outcome;
    Release? found;
    Uri? apk;
    final client = HttpClient()
      ..connectionTimeout = const Duration(seconds: 15);
    try {
      final stable = Uri.parse('$base/scribe-mobile.json');
      final request = await client.getUrl(stable);
      final response = await request.close().timeout(
        const Duration(seconds: 15),
      );
      if (response.statusCode != HttpStatus.ok) {
        throw HttpException('status ${response.statusCode}');
      }
      // A manifest is a line of JSON; anything long is something else.
      final bytes = BytesBuilder(copy: false);
      await for (final chunk in response.timeout(const Duration(seconds: 15))) {
        bytes.add(chunk);
        if (bytes.length > 4096) throw const FormatException('too long');
      }
      final release = Release.parse(utf8.decode(bytes.takeBytes()));
      _readAt = now();
      // The stable address redirects to the release it names today. The APK
      // is fetched from that same release, so a release published between
      // the two requests cannot pair this manifest with another's file.
      final from = response.redirects.isEmpty
          ? stable
          : stable.resolveUri(response.redirects.first.location);
      apk = from.resolve('scribe-mobile.apk');
      if (apk.scheme != stable.scheme) {
        throw const FormatException('redirected off a secure connection');
      }
      if (release.code > own) {
        found = release;
      } else if (manual) {
        outcome = 'Scribe is up to date.';
      }
    } on IOException {
      outcome = 'Could not check for updates. Check the connection.';
    } on TimeoutException {
      outcome = 'Could not check for updates. Check the connection.';
    } on FormatException {
      outcome = 'Could not read the update information.';
    } finally {
      client.close(force: true);
    }
    _set(() {
      _checking = false;
      if (found != null) {
        available = found;
        _apk = apk;
      }
      // The app's own check is nobody's question, so only an update speaks.
      if (manual) message = outcome;
    });
  }

  /// Download the update found and hand it to Android to install.
  Future<void> install() async {
    final release = available;
    final source = _apk;
    if (release == null || source == null || busy) return;
    _set(() {
      progress = 0;
      message = null;
    });
    final file = _download;
    String? failure;
    final client = HttpClient()
      ..connectionTimeout = const Duration(seconds: 15);
    try {
      final request = await client.getUrl(source);
      final response = await request.close().timeout(
        const Duration(seconds: 30),
      );
      if (response.statusCode != HttpStatus.ok) {
        throw HttpException('status ${response.statusCode}');
      }
      final sink = file.openWrite();
      var received = 0;
      try {
        await for (final chunk in response.timeout(
          const Duration(seconds: 30),
        )) {
          received += chunk.length;
          // More than the manifest promised is not the file it described.
          if (received > release.size) throw const FormatException('size');
          sink.add(chunk);
          _set(() => progress = received / release.size);
        }
      } finally {
        await sink.close();
      }
      if (received != release.size) throw const FormatException('size');
      _set(() {
        progress = null;
        installing = true;
      });
      // Returns only if Android did not install it: a success replaces the
      // app, and this process with it.
      await installer.installUpdate(file.path);
    } on PlatformException catch (error) {
      // Backing out of Android's own prompt is a choice, not a failure.
      if (error.code != errorCancelled) {
        failure = error.message ?? 'Android could not install the update.';
      }
    } on IOException {
      failure = 'The update did not download. Check the connection.';
    } on TimeoutException {
      failure = 'The update did not download. Check the connection.';
    } on FormatException {
      failure = 'The update did not download completely.';
    } finally {
      client.close(force: true);
      if (file.existsSync()) file.deleteSync();
    }
    _set(() {
      progress = null;
      installing = false;
      message = failure;
    });
  }

  /// Put a notice away.
  void dismiss() => _set(() => message = null);

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _disposed = true;
    super.dispose();
  }
}
