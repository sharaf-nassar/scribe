import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/storage.dart';
import 'package:scribe_mobile/update.dart';

/// A stand-in for the release page: a manifest and an APK, reached through
/// the redirect the real one answers with.
class _Releases {
  _Releases(this._server);
  final HttpServer _server;
  String manifest = '';
  List<int> apk = const [];
  var apkRequests = 0;
  var latest = 'v9';
  var moveOn = false;

  static Future<_Releases> start() async {
    final releases = _Releases(
      await HttpServer.bind(InternetAddress.loopbackIPv4, 0),
    );
    releases._server.listen((request) async {
      final path = request.uri.path;
      final response = request.response;
      if (path.startsWith('/latest/')) {
        // GitHub answers the stable address with a redirect to the asset.
        await response.redirect(
          Uri.parse(path.replaceFirst('/latest/', '/${releases.latest}/')),
        );
        return;
      }
      if (path == '/v9/scribe-mobile.json') {
        response.write(releases.manifest);
        // A release published right after the manifest was read.
        if (releases.moveOn) releases.latest = 'v10';
      } else if (path == '/v10/scribe-mobile.apk') {
        releases.apkRequests++;
        response.add(const [9, 9, 9, 9, 9]);
      } else if (path == '/v9/scribe-mobile.apk') {
        releases.apkRequests++;
        response.add(releases.apk);
      } else {
        response.statusCode = HttpStatus.notFound;
      }
      await response.close();
    });
    return releases;
  }

  String get base => 'http://127.0.0.1:${_server.port}/latest';
  Future<void> stop() => _server.close(force: true);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  // The test binding answers every request itself unless told not to.
  HttpOverrides.global = null;

  late _Releases releases;
  // What the platform was handed to install, and how it answers.
  List<int>? handed;
  PlatformException? refusal;

  setUp(() async {
    releases = await _Releases.start();
    handed = null;
    refusal = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(platform, (call) async {
          if (call.method == 'appVersion') {
            return {'name': '0.2.5', 'code': 2005};
          }
          if (call.method == 'installUpdate') {
            handed = File(call.arguments as String).readAsBytesSync();
            if (refusal != null) throw refusal!;
            return null;
          }
          throw MissingPluginException();
        });
  });
  tearDown(() async {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(platform, null);
    await releases.stop();
  });

  Updater updater({bool enabled = true}) {
    final value = Updater(base: releases.base, enabled: enabled);
    addTearDown(value.dispose);
    return value;
  }

  test('a manifest is read strictly', () {
    final release = Release.parse(
      '{"version":"0.2.6","version_code":2006,"size":3,"sha256":"00"}',
    );
    expect((release.version, release.code, release.size), ('0.2.6', 2006, 3));
    for (final bad in [
      'not json',
      '[]',
      '{"version":"0.2.6","version_code":2006}',
      '{"version":"0.2.6","version_code":"2006","size":3}',
      '{"version":"0.2.6","version_code":0,"size":3}',
      '{"version":"0.2.6","version_code":2006,"size":0}',
      '{"version":"0.2.6","version_code":2006,"size":999999999999}',
      '{"version":"<b>","version_code":2006,"size":3}',
    ]) {
      expect(() => Release.parse(bad), throwsFormatException, reason: bad);
    }
  });

  test(
    'a newer release is offered, downloaded and handed to Android',
    () async {
      releases
        ..manifest = '{"version":"0.2.6","version_code":2006,"size":5}'
        ..apk = [1, 2, 3, 4, 5];
      final update = updater();
      await update.load();
      expect(update.installed, '0.2.5');
      expect(update.available?.version, '0.2.6');
      expect(update.message, isNull);

      final seen = <double>[];
      update.addListener(() {
        if (update.progress != null) seen.add(update.progress!);
      });
      await update.install();
      expect(handed, [1, 2, 3, 4, 5]);
      expect(seen.last, 1.0);
      // Android answered without replacing the app, so nothing is in flight
      // and the downloaded file is gone.
      expect(update.busy, isFalse);
      expect(
        File('${Directory.systemTemp.path}/scribe-update.apk').existsSync(),
        isFalse,
      );
    },
  );

  test('the APK comes from the release whose manifest was read', () async {
    releases
      ..manifest = '{"version":"0.2.6","version_code":2006,"size":5}'
      ..apk = [1, 2, 3, 4, 5]
      ..moveOn = true;
    final update = updater();
    await update.load();
    expect(releases.latest, 'v10');
    await update.install();
    expect(handed, [1, 2, 3, 4, 5]);
  });

  test('the same or an older release is not an update', () async {
    releases.manifest = '{"version":"0.2.5","version_code":2005,"size":5}';
    final update = updater();
    await update.load();
    expect(update.available, isNull);
    expect(update.message, isNull);
    // Asked for, the same check says what it found.
    await update.check(manual: true);
    expect(update.message, 'Scribe is up to date.');
    update.dismiss();
    expect(update.message, isNull);
  });

  test('a development build never looks', () async {
    releases.manifest = '{"version":"9.0.0","version_code":9000000,"size":5}';
    final update = updater(enabled: false);
    await update.load();
    await update.check(manual: true);
    expect(update.available, isNull);
    expect(update.message, isNull);
  });

  test('a failed check is quiet at launch and explained when asked', () async {
    releases.manifest = 'oops';
    final update = updater();
    await update.load();
    expect((update.available, update.message), (null, null));
    await update.check(manual: true);
    expect(update.message, 'Could not read the update information.');

    await releases.stop();
    await update.check(manual: true);
    expect(update.message, startsWith('Could not check for updates.'));
  });

  test(
    'a download that is not the described file is never installed',
    () async {
      releases.manifest = '{"version":"0.2.6","version_code":2006,"size":5}';
      final update = updater();
      await update.load();
      for (final wrong in [
        [1, 2, 3],
        [1, 2, 3, 4, 5, 6, 7],
      ]) {
        releases.apk = wrong;
        await update.install();
        expect(handed, isNull, reason: '$wrong');
        expect(update.message, 'The update did not download completely.');
        // The update is still on offer, to try again.
        expect(update.available, isNotNull);
        expect(update.busy, isFalse);
      }
    },
  );

  test("Android's refusal is shown and a cancelled prompt is not", () async {
    releases
      ..manifest = '{"version":"0.2.6","version_code":2006,"size":2}'
      ..apk = [1, 2];
    final update = updater();
    await update.load();

    refusal = PlatformException(code: 'install_failed', message: 'No space.');
    await update.install();
    expect(update.message, 'No space.');

    refusal = PlatformException(code: 'cancelled');
    await update.install();
    expect(update.message, isNull);
    expect(update.available, isNotNull);
    expect(releases.apkRequests, 2);
  });
}
