import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/connection.dart';
import 'package:scribe_mobile/main.dart';
import 'package:scribe_mobile/storage.dart';
import 'package:scribe_mobile/widgets.dart';
import 'package:scribe_mobile/windows_screen.dart';

import 'support.dart';

/// Set SCRIBE_SHOTS to a directory to keep a picture of every staged screen.
/// The app blocks device screenshots, so this is how its look is reviewed.
final _shots = Platform.environment['SCRIBE_SHOTS'];

Future<void> _shot(WidgetTester tester, String name) async {
  final directory = _shots;
  if (directory == null) return;
  await tester.runAsync(() async {
    final boundary = tester.renderObject<RenderRepaintBoundary>(
      find.byKey(const ValueKey('shot')),
    );
    final image = await boundary.toImage(
      pixelRatio: tester.view.devicePixelRatio,
    );
    final png = (await image.toByteData(format: ui.ImageByteFormat.png))!;
    image.dispose();
    await Directory(directory).create(recursive: true);
    await File('$directory/$name.png').writeAsBytes(png.buffer.asUint8List());
  });
}

Connection _staged() {
  final link = Connection()
    ..storageReady = true
    ..status = 'Choose a computer';
  link.saved.hosts = const [
    SavedHost(
      address: '192.168.1.51',
      port: 46062,
      tailnet: false,
      name: 'rip',
    ),
    SavedHost(
      address: 'studio.tail4c1e.ts.net',
      port: 46061,
      tailnet: true,
      name: 'studio',
    ),
  ];
  return link;
}

void _connect(Connection link, {bool layout = true}) {
  link
    ..staged = true
    ..host = link.saved.hosts.first
    ..sessions = sampleSessions
    ..windows = layout ? sampleWindows : []
    ..status = 'Connected';
  if (layout) link.previews.addAll(samplePreviews());
}

void _open(Connection link, {required bool control, int columns = 132}) {
  final state = control ? controllingState : viewing;
  link
    ..selected = sampleSessions.first
    ..control = state
    ..status = Connection.controlStatus(state);
  link.frameView.value = frameOf(
    agentScreen,
    columns: columns,
    rows: control ? 30 : 41,
    control: state,
    history: 400,
    cursor: control ? (5, 26) : null,
  );
}

Future<void> _pump(
  WidgetTester tester,
  Connection link, {
  Size size = const Size(412, 892),
}) async {
  tester.view.devicePixelRatio = 2;
  tester.view.physicalSize = size * 2;
  addTearDown(tester.view.reset);
  addTearDown(tester.platformDispatcher.clearAllTestValues);
  await tester.pumpWidget(
    RepaintBoundary(
      key: const ValueKey('shot'),
      child: ScribeApp(connection: link),
    ),
  );
  await _settle(tester);
}

/// Route transitions finish; the breathing state dot never does.
Future<void> _settle(WidgetTester tester) async {
  for (var frame = 0; frame < 8; frame++) {
    await tester.pump(const Duration(milliseconds: 120));
  }
}

void main() {
  setUpAll(loadFonts);
  setUp(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(platform, (call) async {
          if (call.method != 'discoverHosts') throw MissingPluginException();
          return [
            {'name': 'rip', 'address': '192.168.1.51', 'port': 46062},
            {'name': 'workbench', 'address': '192.168.1.77', 'port': 46062},
          ];
        });
  });
  tearDown(
    () => TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(platform, null),
  );

  testWidgets('computers: saved ones, then new ones the network advertises', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    await _pump(tester, link);
    expect(find.text('rip'), findsOneWidget, reason: 'a saved host is not new');
    expect(find.text('workbench'), findsOneWidget);
    expect(find.text('New'), findsOneWidget);
    await _shot(tester, '1-computers');
    await tester.tap(find.byKey(const ValueKey('add-host')));
    await _settle(tester);
    await _shot(tester, '2-add-computer');
  });

  testWidgets('first run explains how to make a computer reachable', (
    tester,
  ) async {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(platform, (call) async => const []);
    final link = _staged()..saved.hosts = [];
    addTearDown(link.dispose);
    await _pump(tester, link);
    expect(find.textContaining('turn on local network access'), findsOneWidget);
    await _shot(tester, '0-first-run');
  });

  testWidgets('windows are pictured under the sessions that need you', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    _connect(link);
    await _pump(tester, link);
    List<String> labels() => tester
        .widgetList<SectionLabel>(find.byType(SectionLabel))
        .map((label) => label.text)
        .toList();
    expect(labels(), ['Needs you', 'Windows']);
    expect(find.byKey(const ValueKey('window-window-a')), findsOneWidget);
    expect(find.text('scribe · quill'), findsOneWidget);
    expect(find.text('4 tabs · 2 need you'), findsOneWidget);
    // A picture says nothing to a screen reader; the card does.
    final semantics = tester.ensureSemantics();
    expect(
      tester.getSemantics(find.byKey(const ValueKey('window-window-a'))),
      isSemantics(
        label: 'Window scribe · quill, 4 tabs · 2 need you',
        isButton: true,
        hasTapAction: true,
      ),
    );
    semantics.dispose();
    await _shot(tester, '3-windows');
    // Searching swaps the pictures for a flat list of matching sessions.
    await tester.enterText(find.byKey(const ValueKey('session-filter')), 'zsh');
    await _settle(tester);
    expect(labels(), ['scribe', 'quill']);
    expect(find.byKey(const ValueKey('window-window-a')), findsNothing);
    // Two sessions called zsh stay distinguishable.
    expect(find.textContaining('0a1b2c3d'), findsOneWidget);
    expect(find.textContaining('9f8e7d6c'), findsOneWidget);
    expect(shortPath('/home/mamba/work/quill'), '~/work/quill');
    await _shot(tester, '3b-search');
  });

  testWidgets('a computer too old to describe its windows lists sessions', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    _connect(link, layout: false);
    await _pump(tester, link);
    final labels = tester
        .widgetList<SectionLabel>(find.byType(SectionLabel))
        .map((label) => label.text)
        .toList();
    expect(labels, ['Needs you', 'scribe', 'quill']);
    expect(
      find.textContaining('Update Scribe on this computer'),
      findsOneWidget,
    );
  });

  testWidgets('a window shows the chosen tab of each workspace and its panes', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    _connect(link);
    await _pump(tester, link);
    await tester.tap(find.byKey(const ValueKey('window-window-a')));
    await _settle(tester);
    expect(link.window, 'window-a');
    Finder pane(int session) =>
        find.byKey(ValueKey('pane-${sampleSessions[session].id}'));
    // The host's active tabs show first: three panes on the left, one right.
    for (final session in [0, 3, 4, 1]) {
      expect(pane(session), findsOneWidget);
    }
    expect(pane(2), findsNothing);
    final semantics = tester.ensureSemantics();
    expect(
      tester.getSemantics(pane(0)),
      isSemantics(
        label: 'Open claude · LAN approval fix, Needs approval',
        isButton: true,
        hasTapAction: true,
      ),
    );
    semantics.dispose();
    await _shot(tester, '3c-window');
    // Choosing another tab changes what this phone shows, and only that.
    // The strip scrolls when a workspace is too narrow for all its tabs.
    await tester.ensureVisible(find.byKey(const ValueKey('tab-ws-scribe-1')));
    await _settle(tester);
    await tester.tap(find.byKey(const ValueKey('tab-ws-scribe-1')));
    await _settle(tester);
    expect(pane(2), findsOneWidget);
    expect(pane(0), findsNothing);
    expect(
      pane(1),
      findsOneWidget,
      reason: 'the other workspace keeps its tab',
    );
    expect(sampleWindows.first.workspaces.first.activeTab, 0);
    await _shot(tester, '3d-window-tab');
    // A window that closes on the computer takes its screen with it.
    link
      ..windows = [sampleWindows.last]
      ..showWindow(null);
    await _settle(tester);
    expect(
      find.byKey(const ValueKey('window-window-b')).hitTestable(),
      findsOneWidget,
    );
  });

  testWidgets('a watched session offers control and says typing is off', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    _connect(link);
    _open(link, control: false);
    await _pump(tester, link);
    expect(find.text('Viewing'), findsOneWidget);
    expect(find.text('Take control'), findsOneWidget);
    expect(find.byKey(const ValueKey('modifier-ctrl')), findsNothing);
    await _shot(tester, '4-watching');
    await tester.tap(find.byKey(const ValueKey('fit-width')));
    await _settle(tester);
    expect(link.fontSize, lessThan(6));
    await _shot(tester, '5-fit-width');
    await tester.tap(find.byKey(const ValueKey('fit-width')));
    await tester.pump(const Duration(seconds: 1));
    expect(link.fontSize, 13);
    // A dropped link dims the stale screen and offers a way back.
    link
      ..staged = false
      ..error = 'The connection to rip was lost.'
      ..status = 'Disconnected'
      ..report('The connection to rip was lost.');
    await _settle(tester);
    expect(find.text('Reconnect'), findsOneWidget);
    await _shot(tester, '6-disconnected');
  });

  testWidgets('a controlled session swaps the bar for the key row', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    _connect(link);
    _open(link, control: true, columns: 58);
    await _pump(tester, link);
    tester.view.viewInsets = const FakeViewPadding(bottom: 560);
    await _settle(tester);
    expect(find.text('Take control'), findsNothing);
    final semantics = tester.ensureSemantics();
    expect(
      tester.getSemantics(find.byKey(const ValueKey('you-control'))),
      isSemantics(label: 'You control this session', isLiveRegion: true),
    );
    // One tap arms Ctrl for the next key, a second locks it, a third clears.
    final ctrl = find.byKey(const ValueKey('modifier-ctrl'));
    await tester.tap(ctrl);
    await tester.pump();
    expect(
      tester.getSemantics(ctrl),
      isSemantics(
        label: 'Control modifier for the next key',
        isButton: true,
        hasToggledState: true,
        isToggled: true,
        hasTapAction: true,
      ),
    );
    await _shot(tester, '7-in-control');
    await tester.tap(ctrl);
    await tester.pump();
    expect(link.lockedMods, isNot(0));
    expect(
      tester.getSemantics(ctrl),
      isSemantics(
        label: 'Control modifier, locked',
        isButton: true,
        hasToggledState: true,
        isToggled: true,
        hasTapAction: true,
      ),
    );
    await tester.tap(ctrl);
    await tester.pump();
    expect(link.mods, 0);
    semantics.dispose();
    await tester.tap(find.byKey(const ValueKey('more-keys')));
    await _settle(tester);
    expect(find.text('^C'), findsOneWidget);
    await _shot(tester, '8-more-keys');
  });

  testWidgets('every screen survives a small phone at large text', (
    tester,
  ) async {
    tester.platformDispatcher.textScaleFactorTestValue = 1.5;
    final link = _staged();
    addTearDown(link.dispose);
    await _pump(tester, link, size: const Size(320, 568));
    expect(tester.takeException(), isNull);
    // Every screen keeps laying out under the one in front, so each is
    // checked at the height a sideways phone with its keyboard up leaves.
    Future<void> squeeze() async {
      tester.view.physicalSize = const Size(640, 150) * 2;
      await _settle(tester);
      expect(tester.takeException(), isNull);
      tester.view.physicalSize = const Size(320, 568) * 2;
      await _settle(tester);
    }

    await squeeze();
    _connect(link);
    link.report(null);
    await _settle(tester);
    expect(tester.takeException(), isNull);
    await squeeze();
    link.showWindow('window-a');
    await _settle(tester);
    expect(tester.takeException(), isNull);
    await squeeze();
    _open(link, control: false);
    link.report(null);
    await _settle(tester);
    expect(tester.takeException(), isNull);
    await _shot(tester, '9-small-large-text');
    link
      ..control = controllingState
      ..report(null);
    await _settle(tester);
    expect(tester.takeException(), isNull);
    // On its side with the keyboard up, the header gives way to the terminal.
    tester.view.physicalSize = const Size(640, 150) * 2;
    await _settle(tester);
    expect(tester.takeException(), isNull);
    expect(find.byTooltip('Back'), findsNothing);
    expect(find.byKey(const ValueKey('modifier-ctrl')), findsOneWidget);
  });
}
