import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/device.dart';
import 'package:scribe_mobile/update.dart';

import 'support.dart';

/// A stand-in for the release page: a manifest and an APK, reached through
/// the redirect the real one answers with.
class _Releases {
  _Releases(this._server);
  final HttpServer _server;
  String manifest = '';
  List<int> apk = const [];
  var apkRequests = 0;
  var manifestRequests = 0;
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
        releases.manifestRequests++;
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
  // Android's installer: what it was handed, and how it answers.
  late FakeInstaller android;

  setUp(() async {
    releases = await _Releases.start();
    fakeDevice();
    final real = installer;
    installer = android = FakeInstaller();
    addTearDown(() => installer = real);
  });
  tearDown(() => releases.stop());

  // The clock the updater reads, which a test moves.
  var clock = DateTime(2026, 12, 18, 9);

  Updater updater({bool enabled = true}) {
    final value = Updater(
      base: releases.base,
      enabled: enabled,
      now: () => clock,
    );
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

  test('the app reads what the release build writes, where it puts it', () {
    // The manifest the build script prints, with values filled in as it
    // would fill them, must be one this app can read.
    final script = File('../../dist/ci/build-android-apk.sh')
        .readAsStringSync();
    final format = RegExp(r"printf '(\{.*\})\\n'").firstMatch(script)![1]!;
    final written = format
        .replaceFirst('%s', '1.2.3')
        .replaceFirst('%d', '1002003')
        .replaceFirst('%d', '42')
        .replaceFirst('%s', 'ab' * 32);
    final release = Release.parse(written);
    expect(
      (release.version, release.code, release.size),
      ('1.2.3', 1002003, 42),
    );
    // Both files are published under the names the app asks for.
    expect(script, contains('/scribe-mobile.apk"'));
    expect(script, contains('/scribe-mobile.json"'));
    // The link in the desktop's settings window is the same place.
    final desktop = File(
      '../../crates/scribe-client/src/settings/mobile_app.rs',
    ).readAsStringSync();
    expect(desktop, contains('"$updateBase/scribe-mobile.apk"'));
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
      expect(android.handed, [1, 2, 3, 4, 5]);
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
    expect(android.handed, [1, 2, 3, 4, 5]);
  });

  test('coming back to the app looks again once a day', () async {
    releases.manifest = '{"version":"0.2.5","version_code":2005,"size":5}';
    final update = updater();
    await update.load();
    expect(releases.manifestRequests, 1);

    // Back within the day: the reading from launch still stands.
    clock = clock.add(const Duration(hours: 23));
    await update.checkIfDue();
    expect(releases.manifestRequests, 1);

    // A day on, a release has come out; returning to the app finds it.
    releases.manifest = '{"version":"0.2.6","version_code":2006,"size":5}';
    clock = clock.add(const Duration(hours: 1));
    TestWidgetsFlutterBinding.instance.handleAppLifecycleStateChanged(
      AppLifecycleState.resumed,
    );
    for (var i = 0; i < 100 && update.available == null; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 20));
    }
    expect(update.available?.version, '0.2.6');
    expect(releases.manifestRequests, 2);
    // Quietly: nobody asked, so there is nothing to say but the offer.
    expect(update.message, isNull);
  });

  test('a check that failed is tried again on the next return', () async {
    releases.manifest = 'oops';
    final update = updater();
    await update.load();
    releases.manifest = '{"version":"0.2.6","version_code":2006,"size":5}';
    await update.checkIfDue();
    expect(update.available?.version, '0.2.6');
  });

  test("the app's own check leaves a showing notice alone", () async {
    releases
      ..manifest = '{"version":"0.2.6","version_code":2006,"size":5}'
      ..apk = [1, 2, 3];
    final update = updater();
    await update.load();
    await update.install();
    expect(update.message, 'The update did not download completely.');
    clock = clock.add(const Duration(days: 2));
    await update.checkIfDue();
    expect(update.message, 'The update did not download completely.');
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
        expect(android.handed, isNull, reason: '$wrong');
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

    android.refusal = PlatformException(
      code: errorInstallFailed,
      message: 'No space.',
    );
    await update.install();
    expect(update.message, 'No space.');

    android.refusal = PlatformException(code: errorCancelled);
    await update.install();
    expect(update.message, isNull);
    expect(update.available, isNotNull);
    expect(releases.apkRequests, 2);
  });
}
