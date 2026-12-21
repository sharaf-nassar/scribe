import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/windows_screen.dart';

/// The fixture host: the emulator's alias for its machine unless the driver
/// tunnels a physical device to it.
const testHost = String.fromEnvironment('TEST_HOST', defaultValue: '10.0.2.2');

/// Whether the fixture is reached over Tailscale: the app then adds it by
/// that method, which checks the phone's VPN and dials the Tailscale address.
const testTailscale = bool.fromEnvironment('TEST_TAILSCALE');

/// Wait for an iPhone simulator to finish starting the app. Flutter turns
/// accessibility on in every simulator a moment after launch, and a test
/// that was already running when it did is failed for a handle it never
/// took. A real iPhone turns nothing on, so this gives up after a moment.
Future<void> settleSimulator() async {
  if (defaultTargetPlatform != TargetPlatform.iOS) return;
  final dispatcher = WidgetsBinding.instance.platformDispatcher;
  final deadline = DateTime.now().add(const Duration(seconds: 5));
  while (!dispatcher.semanticsEnabled && DateTime.now().isBefore(deadline)) {
    await Future<void>.delayed(const Duration(milliseconds: 100));
  }
  // The binding takes its handle in the same turn the setting arrives.
  await Future<void>.delayed(const Duration(milliseconds: 100));
}

Future<void> waitFor(
  WidgetTester tester,
  Finder finder, {
  Duration timeout = const Duration(seconds: 20),
  Duration step = const Duration(milliseconds: 100),
}) async {
  final deadline = DateTime.now().add(timeout);
  while (finder.evaluate().isEmpty) {
    if (DateTime.now().isAfter(deadline)) {
      // The app blocks screenshots, so name what the screen showed instead.
      final shown = tester
          .widgetList<Text>(find.byType(Text))
          .map((text) => text.data)
          .whereType<String>()
          .join(' | ');
      fail('Timed out waiting for $finder. On screen: $shown');
    }
    await tester.pump(step);
  }
}

Future<void> tapVisible(WidgetTester tester, Finder finder) async {
  final deadline = DateTime.now().add(const Duration(seconds: 5));
  while (true) {
    await tester.ensureVisible(finder);
    // Long enough for a sheet or a screen to arrive. Waiting for everything
    // to come to rest would never end where a state dot is breathing.
    await tester.pump(const Duration(milliseconds: 300));
    if (finder.hitTestable().evaluate().isNotEmpty) break;
    if (DateTime.now().isAfter(deadline)) {
      fail('Control remains clipped: $finder');
    }
  }
  await tester.tap(finder);
}

/// Sets a field through its controller. Injected IME text reaches the
/// framework only in debug builds, so the profile soak cannot use enterText.
Future<void> setField(WidgetTester tester, Finder finder, String text) async {
  tester.widget<TextField>(finder).controller!.text = text;
  await tester.pump();
}

Finder key(String name) => find.byKey(ValueKey(name));

/// Add the fixture host by address and accept its fingerprint, which must be
/// the one the fixture announced.
Future<void> addFixtureHost(
  WidgetTester tester,
  String port,
  String fingerprint,
) async {
  // The button is live once the encrypted saved state has loaded.
  await waitFor(
    tester,
    find.byWidgetPredicate(
      (widget) =>
          widget is FilledButton &&
          widget.key == const ValueKey('add-host') &&
          widget.onPressed != null,
    ),
  );
  await tapVisible(tester, key('add-host'));
  await waitFor(tester, key('host-address'));
  // Choosing the method resets the port, so it comes before the fields.
  if (testTailscale) await tapVisible(tester, find.text('Tailscale'));
  await setField(tester, key('host-address'), testHost);
  await setField(tester, key('host-port'), port);
  await tapVisible(tester, find.text('Connect'));
  await waitFor(tester, find.text('Is this your computer?'));
  final shown = tester.widget<Text>(key('fingerprint')).data!;
  expect(shown.replaceAll(RegExp(r'\s'), ''), fingerprint);
  // And the six words the computer shows for itself, to compare by eye.
  expect(
    tester.widget<Text>(key('fingerprint-words')).data!.split(' '),
    hasLength(6),
  );
  await tapVisible(tester, key('trust-host'));
}

/// Open [session] by tapping its pane, choosing its workspace first when
/// another one of the window is showing.
Future<void> openSession(
  WidgetTester tester,
  String session, {
  Duration step = const Duration(milliseconds: 100),
}) async {
  // A screen being left is still sliding away, so take what is in front.
  final pane = key('pane-$session').hitTestable();
  final entries = find.byType(WorkspaceEntry).hitTestable();
  await waitFor(tester, entries, step: step);
  for (var index = 0; pane.evaluate().isEmpty; index++) {
    expect(index, lessThan(entries.evaluate().length), reason: 'no such pane');
    await tester.tap(entries.at(index));
    await tester.pump(const Duration(milliseconds: 100));
  }
  await tester.tap(pane);
}

/// Whether the fixture host shares its sessions instead of handing over
/// control.
const sharedHost = bool.fromEnvironment('SHARED');

/// Open [session] from the windows screen and get to where typing works:
/// by taking control, or at once on a host that shares.
Future<void> openAndControl(WidgetTester tester, String session) async {
  await openSession(tester, session);
  if (sharedHost) {
    await waitFor(tester, key('shared-session'));
    expect(find.text('Take control'), findsNothing);
    return;
  }
  await waitFor(tester, find.text('Viewing'));
  await waitFor(
    tester,
    find.byWidgetPredicate(
      (widget) =>
          widget is FilledButton &&
          widget.key == const ValueKey('session-control') &&
          widget.onPressed != null,
    ),
  );
  await tapVisible(tester, find.text('Take control'));
  await waitFor(tester, key('you-control'));
}

/// Give control back through the session menu. A sharing host handed none
/// over, so there is nothing to give back.
Future<void> releaseControl(WidgetTester tester) async {
  if (sharedHost) return;
  await tapVisible(tester, key('session-menu'));
  await waitFor(tester, key('release-control'));
  await tapVisible(tester, key('release-control'));
  await waitFor(tester, find.text('Viewing'));
}

/// Go back, screen by screen, to the first one.
Future<void> backToComputers(WidgetTester tester) async {
  // Every screen underneath keeps its own back button, so take the top one.
  // A sheet that is still closing covers it for a moment.
  final back = find.byTooltip('Back').hitTestable();
  final home = find.text('Add a computer').hitTestable();
  for (var screens = 0; screens < 4 && home.evaluate().isEmpty; screens++) {
    await waitFor(tester, back);
    await tester.tap(back);
    // Long enough for the screen to slide away; a working session's dot
    // never stops animating, so there is nothing to settle on.
    await tester.pump(const Duration(milliseconds: 400));
  }
  await waitFor(tester, home);
}
