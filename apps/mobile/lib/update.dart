import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import 'storage.dart';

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
class Updater extends ChangeNotifier {
  Updater({this.base = updateBase, this.enabled = updatesEnabled});
  final String base;
  final bool enabled;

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

  /// Learn this app's version, then look for a newer one.
  Future<void> load() async {
    if (!enabled) return;
    // An update that installed took this process with it, file still on disk.
    if (_download.existsSync()) _download.deleteSync();
    try {
      final info = await platform.invokeMapMethod<String, Object?>(
        'appVersion',
      );
      _set(() {
        installed = info?['name'] as String?;
        _installedCode = info?['code'] as int?;
      });
    } on PlatformException {
      return;
    } on MissingPluginException {
      return;
    }
    await check();
  }

  /// Look for a newer release. A check the user asked for says what it
  /// found; the one at launch stays quiet unless there is an update.
  Future<void> check({bool manual = false}) async {
    final own = _installedCode;
    if (!enabled || own == null || busy) return;
    _set(() {
      _checking = true;
      message = null;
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
      // The check at launch is nobody's question, so only an update speaks.
      message = manual ? outcome : null;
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
      await platform.invokeMethod<void>('installUpdate', file.path);
    } on PlatformException catch (error) {
      // Backing out of Android's own prompt is a choice, not a failure.
      if (error.code != 'cancelled') {
        failure = error.message ?? 'Android could not install the update.';
      }
    } on MissingPluginException {
      failure = 'This device cannot install updates from the app.';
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
    _disposed = true;
    super.dispose();
  }
}
