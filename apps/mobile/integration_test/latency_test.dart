import 'dart:convert';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:scribe_mobile/main.dart';
import 'package:scribe_mobile/src/rust/frb_generated.dart';
import 'package:scribe_mobile/terminal_view.dart';

import 'support.dart';

/// Times a hardware key stroke to its painted echo, records frame timings
/// while typing and during a second of scrolling output, and times a
/// reconnect back to a painted viewport. The host fixture echoes input.
/// Figures mean something only from a profile build on a real device.
void main() {
  final binding = IntegrationTestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async => RustLib.init());

  testWidgets('key echo latency, frame times and reconnect recovery', (
    tester,
  ) async {
    const port = String.fromEnvironment('TEST_PORT');
    const fingerprint = String.fromEnvironment('TEST_FINGERPRINT');
    const session = String.fromEnvironment('TEST_SESSION');
    const fast = Duration(milliseconds: 1);
    // Paint the app's own frames as a normal launch would, not only on pumps.
    binding.framePolicy = LiveTestWidgetsFlutterBindingFramePolicy.fullyLive;
    await tester.pumpWidget(const ScribeApp());
    await addFixtureHost(tester, port, fingerprint);
    await openAndControl(tester, session);
    Finder shows(String text) => find.byWidgetPredicate(
      (widget) =>
          widget is SessionViewport &&
          widget.transcript.replaceAll('\n', '').contains(text),
    );
    final echoes = <int>[];
    var typed = '';
    // The engine reports frame timings in batches of up to a second, so wait
    // out the old ones before recording and the last ones after.
    final timings = <ui.FrameTiming>[];
    await tester.pump(const Duration(seconds: 2));
    void record(List<ui.FrameTiming> batch) => timings.addAll(batch);
    binding.addTimingsCallback(record);
    for (var index = 0; index < 60; index++) {
      final character = String.fromCharCode(0x61 + index % 26);
      typed += character;
      final watch = Stopwatch()..start();
      // Profile builds carry no key debug names, so the simulator cannot
      // derive the physical key and needs it spelled out.
      await tester.sendKeyEvent(
        LogicalKeyboardKey.keyA,
        character: character,
        physicalKey: PhysicalKeyboardKey.keyA,
      );
      await waitFor(tester, shows(typed), step: fast);
      echoes.add(watch.elapsedMilliseconds);
      // Let the link go idle so every sample starts from rest.
      await tester.pump(const Duration(milliseconds: 150));
    }
    // Ctrl+B asks the fixture for a second of scrolling coloured lines.
    await tester.sendKeyDownEvent(
      LogicalKeyboardKey.controlLeft,
      physicalKey: PhysicalKeyboardKey.controlLeft,
    );
    await tester.sendKeyEvent(
      LogicalKeyboardKey.keyB,
      physicalKey: PhysicalKeyboardKey.keyB,
    );
    await tester.sendKeyUpEvent(
      LogicalKeyboardKey.controlLeft,
      physicalKey: PhysicalKeyboardKey.controlLeft,
    );
    await waitFor(tester, shows('199 scroll'), step: fast);
    await tester.pump(const Duration(seconds: 2));
    binding.removeTimingsCallback(record);
    await releaseControl(tester);
    await backToComputers(tester);
    // Recovery: a saved host back to a painted viewport of the same session.
    final recovery = Stopwatch()..start();
    await tester.tap(find.textContaining('$testHost:$port'));
    final row = find.byKey(ValueKey('session-$session'));
    // The list being left is still sliding away, so take the one in front.
    await waitFor(tester, row.hitTestable(), step: fast);
    await tester.tap(row.hitTestable());
    await waitFor(tester, find.byType(SessionViewport), step: fast);
    final recovered = recovery.elapsedMilliseconds;
    echoes.sort();
    double at(List<int> sorted, double fraction) =>
        sorted[(sorted.length * fraction).ceil() - 1] / 1000;
    final build =
        timings.map((frame) => frame.buildDuration.inMicroseconds).toList()
          ..sort();
    final raster =
        timings.map((frame) => frame.rasterDuration.inMicroseconds).toList()
          ..sort();
    debugPrint(
      'MEASURED ${jsonEncode({
        'echo_samples': echoes.length,
        'echo_ms_p50': echoes[echoes.length ~/ 2],
        'echo_ms_p95': echoes[(echoes.length * 0.95).ceil() - 1],
        'echo_ms_max': echoes.last,
        'recovery_ms': recovered,
        'frames': timings.length,
        for (final (name, micros) in [('build', build), ('raster', raster)]) ...{'${name}_ms_p50': at(micros, 0.5), '${name}_ms_p95': at(micros, 0.95), '${name}_ms_p99': at(micros, 0.99), '${name}_ms_max': micros.last / 1000},
      })}',
    );
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
  });
}
