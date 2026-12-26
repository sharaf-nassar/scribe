import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/board_screen.dart';
import 'package:scribe_mobile/update.dart';
import 'package:scribe_mobile/connection.dart';
import 'package:scribe_mobile/device.dart';
import 'package:scribe_mobile/hosts_screen.dart';
import 'package:scribe_mobile/main.dart';
import 'package:scribe_mobile/src/rust/api/simple.dart';
import 'package:scribe_mobile/src/rust/frb_generated.dart';
import 'package:scribe_mobile/storage.dart';
import 'package:scribe_mobile/terminal_view.dart';
import 'package:scribe_mobile/widgets.dart';
import 'package:scribe_mobile/window_map.dart';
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

void _open(
  Connection link, {
  required bool control,
  int columns = 132,
  ControlState? as,
}) {
  final state = as ?? (control ? controllingState : viewing);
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
  Updater? updater,
}) async {
  tester.view.devicePixelRatio = 2;
  tester.view.physicalSize = size * 2;
  addTearDown(tester.view.reset);
  addTearDown(tester.platformDispatcher.clearAllTestValues);
  await tester.pumpWidget(
    RepaintBoundary(
      key: const ValueKey('shot'),
      child: ScribeApp(connection: link, updater: updater),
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
  setUpAll(() async {
    await loadFonts();
    // The fingerprint's words come from the Rust side.
    await RustLib.init();
  });
  late FakeDevice phone;
  setUp(() {
    phone = fakeDevice()
      ..hosts = [
        HostAdvert(name: 'rip', address: '192.168.1.51', port: 46062),
        HostAdvert(name: 'workbench', address: '192.168.1.77', port: 46062),
      ];
  });

  testWidgets('computers: saved ones, then new ones the network advertises', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    await _pump(tester, link);
    expect(find.text('rip'), findsOneWidget, reason: 'a saved host is not new');
    expect(find.text('workbench'), findsOneWidget);
    expect(find.text('New'), findsOneWidget);
    // The demo stays on offer below real computers, and is not one of them.
    expect(find.byKey(const ValueKey('demo-host')), findsOneWidget);
    expect(link.saved.hosts, isNot(contains(demoHost)));
    await _shot(tester, '1-computers');
    await tester.tap(find.byKey(const ValueKey('add-host')));
    await _settle(tester);
    await _shot(tester, '2-add-computer');
  });

  testWidgets('a new computer is confirmed by the words it shows for itself', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    await _pump(tester, link);
    final fingerprint = '3fa9c1d2' * 8;
    final answer = confirmHostSheet(
      tester.element(find.byKey(const ValueKey('add-host'))),
      link.saved.hosts.first,
      fingerprint,
    );
    await _settle(tester);
    // Six words to compare with the computer's settings, and every digit
    // for anyone who would rather.
    final words = tester.widget<Text>(
      find.byKey(const ValueKey('fingerprint-words')),
    );
    expect(words.data, fingerprintWords(fingerprint: fingerprint));
    expect(words.data!.split(' '), hasLength(6));
    expect(find.textContaining('beside "This device"'), findsOneWidget);
    expect(
      tester
          .widget<Text>(find.byKey(const ValueKey('fingerprint')))
          .data!
          .replaceAll(RegExp(r'\s'), ''),
      fingerprint,
    );
    await _shot(tester, '2b-confirm-computer');
    await tester.tap(find.byKey(const ValueKey('trust-host')));
    await _settle(tester);
    expect(await answer, isTrue);
  });

  testWidgets('a newer release is offered above the computers', (tester) async {
    final link = _staged();
    addTearDown(link.dispose);
    final updater = Updater(enabled: true)
      ..installed = '0.2.5'
      ..available = const Release(version: '0.2.6', code: 2006, size: 1);
    addTearDown(updater.dispose);
    await _pump(tester, link, updater: updater);
    expect(find.text('Scribe 0.2.6 is available.'), findsOneWidget);
    expect(find.widgetWithText(TextButton, 'Update'), findsOneWidget);
    // A released build names itself where a development build says it is one.
    expect(find.text('Scribe 0.2.5'), findsOneWidget);
    expect(find.textContaining('Development build'), findsNothing);
    await _shot(tester, '1-update-available');

    // Each stage of taking it replaces the offer, and none can be tapped.
    updater
      ..progress = 0.42
      ..notifyListeners();
    await _settle(tester);
    expect(find.text('Downloading Scribe 0.2.6: 42%'), findsOneWidget);
    expect(find.byType(TextButton), findsNothing);
    updater
      ..progress = null
      ..installing = true
      ..notifyListeners();
    await _settle(tester);
    expect(find.textContaining('Scribe closes to finish'), findsOneWidget);
    updater
      ..installing = false
      ..message = 'The update did not download completely.'
      ..notifyListeners();
    await _settle(tester);
    expect(find.widgetWithText(TextButton, 'Try again'), findsOneWidget);

    // The menu offers a check and says which version this is.
    await tester.tap(find.byTooltip('About'));
    await _settle(tester);
    expect(find.text('Check for updates'), findsOneWidget);
    expect(find.text('This is Scribe 0.2.5.'), findsOneWidget);
  });

  testWidgets('a development build offers no updates', (tester) async {
    final link = _staged();
    addTearDown(link.dispose);
    await _pump(tester, link);
    expect(find.textContaining('Development build'), findsOneWidget);
    await tester.tap(find.byTooltip('About'));
    await _settle(tester);
    expect(find.text('Check for updates'), findsNothing);
  });

  testWidgets('first run explains how to make a computer reachable', (
    tester,
  ) async {
    phone.hosts = const [];
    final link = _staged()..saved.hosts = [];
    addTearDown(link.dispose);
    await _pump(tester, link);
    expect(find.textContaining('turn on local network access'), findsOneWidget);
    // With no computer yet, the demo is the one thing there is to open.
    expect(find.text('Demo computer'), findsOneWidget);
    expect(find.textContaining('Nothing leaves this phone'), findsOneWidget);
    await _shot(tester, '0-first-run');
  });

  testWidgets('a window lists its workspaces and draws the chosen one', (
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
    expect(labels(), ['Needs you', 'Window 1', 'Window 2']);
    expect(find.text('4 tabs · 2 need you'), findsOneWidget);
    Finder pane(int session) =>
        find.byKey(ValueKey('pane-${sampleSessions[session].id}'));
    final scribe = find.byKey(const ValueKey('workspace-ws-scribe'));
    final quill = find.byKey(const ValueKey('workspace-ws-quill'));
    // The first workspace is drawn; the other is only an entry.
    for (final session in [0, 3, 4]) {
      expect(pane(session), findsOneWidget);
    }
    expect(pane(1), findsNothing);
    // An entry says in words what its colour and dot show.
    final semantics = tester.ensureSemantics();
    expect(
      tester.getSemantics(scribe),
      isSemantics(
        label: 'Workspace scribe, 2 tabs, Needs approval',
        isButton: true,
        hasSelectedState: true,
        isSelected: true,
        hasTapAction: true,
      ),
    );
    expect(
      tester.getSemantics(pane(0)),
      isSemantics(
        label: 'Open claude · LAN approval fix, Needs approval',
        isButton: true,
        hasTapAction: true,
      ),
    );
    semantics.dispose();
    await _shot(tester, '3-windows');
    // A tab switches what the phone shows and nothing on the computer.
    await tester.tap(find.byKey(const ValueKey('tab-ws-scribe-1')));
    await _settle(tester);
    expect(pane(2), findsOneWidget);
    expect(pane(0), findsNothing);
    expect(sampleWindows.first.workspaces.first.activeTab, 0);
    // Choosing another workspace swaps what is drawn under the entries.
    await tester.tap(quill);
    await _settle(tester);
    expect(pane(1), findsOneWidget);
    expect(pane(2), findsNothing);
    await _shot(tester, '3a-workspace');
    // Coming back, a workspace still shows the tab chosen for it.
    await tester.tap(scribe);
    await _settle(tester);
    expect(pane(2), findsOneWidget);
    // Searching swaps the pictures for a flat list of matching sessions.
    await tester.enterText(find.byKey(const ValueKey('session-filter')), 'zsh');
    await _settle(tester);
    expect(labels(), ['scribe', 'quill']);
    expect(scribe, findsNothing);
    // Two sessions called zsh stay distinguishable.
    expect(find.textContaining('0a1b2c3d'), findsOneWidget);
    expect(find.textContaining('9f8e7d6c'), findsOneWidget);
    expect(shortPath('/home/mamba/work/quill'), '~/work/quill');
    await _shot(tester, '3b-search');
  });

  testWidgets('a window with many workspaces stays one screen wide', (
    tester,
  ) async {
    final dense = denseWindow();
    final link = _staged();
    addTearDown(link.dispose);
    link
      ..staged = true
      ..host = link.saved.hosts.first
      ..sessions = dense.sessions
      ..windows = [dense.window]
      ..status = 'Connected';
    link.previews.addAll({
      for (final (index, item) in dense.sessions.indexed)
        item.id: frameOf(
          index.isEven ? agentScreen : shellScreen,
          columns: 104,
          rows: 22,
        ),
    });
    await _pump(tester, link);
    // Nine workspaces are nine entries, and one picture as wide as the phone.
    expect(find.byType(WorkspaceEntry), findsNWidgets(9));
    expect(find.byType(WorkspaceMap), findsOneWidget);
    expect(tester.getSize(find.byType(WorkspaceMap)).width, 412 - 24);
    for (final entry in tester.widgetList<WorkspaceEntry>(
      find.byType(WorkspaceEntry),
    )) {
      final size = tester.getSize(find.byWidget(entry));
      expect(size.height, 44);
      expect(size.width, greaterThanOrEqualTo(64));
    }
    await _shot(tester, '3e-dense');
    // A workspace with more tabs than fit keeps each wide enough to touch.
    await tester.tap(find.byKey(const ValueKey('workspace-dense-ws-8')));
    await _settle(tester);
    final tab = find.byKey(const ValueKey('tab-dense-ws-8-0'));
    expect(tester.getSize(tab).width, greaterThanOrEqualTo(104));
    // The rest are a sideways scroll of that bar away.
    final last = find.byKey(const ValueKey('tab-dense-ws-8-5'));
    expect(last.hitTestable(), findsNothing);
    await tester.scrollUntilVisible(
      last,
      120,
      scrollable: find
          .descendant(
            of: find.byType(WorkspaceMap),
            matching: find.byType(Scrollable),
          )
          .first,
    );
    await tester.tap(last);
    await _settle(tester);
    expect(find.byKey(const ValueKey('pane-dense-8-5')), findsOneWidget);
    expect(tester.takeException(), isNull);
    await _shot(tester, '3f-dense-workspace');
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

  testWidgets('a session whose screen is not ready says so over the last one', (
    tester,
  ) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: frameOf(const ['ready'], columns: 24, rows: 4),
    );
    final link = Connection(dial: (FakeHost()..answers.add(remote)).dial);
    await link.connect(demoHost);
    await link.open(link.sessions.first);
    await _pump(tester, link);
    expect(find.text('Viewing'), findsOneWidget);

    remote.failing['frame'] = const Failure(
      code: FailureCode.notReady,
      message: 'That session is not ready yet.',
    );
    await tester.pump(const Duration(milliseconds: 50));
    await tester.pump();
    expect(find.text('Waiting for a screen'), findsOneWidget);
    expect(
      find.text('Typing is off until the screen updates.'),
      findsOneWidget,
    );
    expect(find.text('Reconnect'), findsNothing);
    expect(
      tester
          .widget<FilledButton>(find.byKey(const ValueKey('session-control')))
          .onPressed,
      isNull,
    );
    link.leaveHost();
    await _settle(tester);
  });

  testWidgets('a shared session types at once and has nothing to take', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    _connect(link);
    _open(link, control: false, as: sharingState, columns: 58);
    await _pump(tester, link);
    // The key row is there from the start: no bar, no control to take.
    expect(find.text('Take control'), findsNothing);
    expect(find.byKey(const ValueKey('modifier-ctrl')), findsOneWidget);
    expect(link.canType && link.sharing && !link.controlling, isTrue);
    final semantics = tester.ensureSemantics();
    expect(
      tester.getSemantics(find.byKey(const ValueKey('shared-session'))),
      isSemantics(
        label: 'Typing is shared with the computer',
        isLiveRegion: true,
      ),
    );
    semantics.dispose();
    await _shot(tester, '7a-shared');
    // The computer keeps its own size, and there is no control to release.
    await tester.tap(find.byKey(const ValueKey('session-menu')));
    await _settle(tester);
    expect(find.text('Select and copy text'), findsOneWidget);
    expect(find.byKey(const ValueKey('fit-to-phone')), findsNothing);
    expect(find.byKey(const ValueKey('release-control')), findsNothing);
  });

  testWidgets('a shared fullscreen app scrolls only after opting in', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    _connect(link);
    _open(link, control: false, as: sharingState);
    link.frameView.value = frameOf(
      const ['Pi'],
      columns: 58,
      rows: 30,
      control: sharingState,
      wheel: true,
    );
    await _pump(tester, link);
    SessionViewport viewport() => tester.widget(find.byType(SessionViewport));
    expect(viewport().onWheel, isNull);
    await tester.tap(find.byKey(const ValueKey('session-menu')));
    await _settle(tester);
    await tester.tap(find.byKey(const ValueKey('scroll-app')));
    await _settle(tester);
    expect(viewport().onWheel, isNotNull);
    link
      ..control = viewing
      ..report(null);
    await _settle(tester);
    expect(viewport().onWheel, isNull);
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

  testWidgets('a session in a project shows its runs and its board', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    _connect(link);
    _open(link, control: false);
    await _pump(tester, link);
    // A project with neither runs nor a board takes no room.
    final bare = tester.getSize(find.byType(SessionViewport)).height;
    expect(find.byKey(const ValueKey('project-ci')), findsNothing);
    expect(find.byKey(const ValueKey('project-board')), findsNothing);
    final copied = <String>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async {
        if (call.method == 'Clipboard.setData') {
          copied.add((call.arguments as Map)['text'] as String);
        }
        return null;
      },
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        null,
      ),
    );

    link
      ..project = sampleProject()
      ..lanes = sampleLanes()
      ..report(null);
    await _settle(tester);
    // The push still going speaks for the bar, with the other one counted.
    expect(
      find.text('CI running  main +1', findRichText: true),
      findsOneWidget,
    );
    // Sharing the line with the runs, the board says the one thing first.
    expect(
      find.text('Beads  2 in progress', findRichText: true),
      findsOneWidget,
    );
    expect(tester.getSize(find.byType(SessionViewport)).height, bare - 44);
    final semantics = tester.ensureSemantics();
    expect(
      tester.getSemantics(find.byKey(const ValueKey('project-ci'))),
      isSemantics(
        label: 'CI running on main, and 1 more. Show runs.',
        isButton: true,
        hasTapAction: true,
      ),
    );
    expect(
      tester.getSemantics(find.byKey(const ValueKey('project-board'))),
      isSemantics(
        label: 'Beads, 2 in progress · 4 ready · 1 blocked. Show the board.',
        isButton: true,
        hasTapAction: true,
      ),
    );
    semantics.dispose();
    await _shot(tester, '11-project-bar');

    // The runs: every push with each of its workflows, and a link to copy.
    await tester.tap(find.byKey(const ValueKey('project-ci')));
    await _settle(tester);
    expect(find.text('CI runs'), findsOneWidget);
    expect(find.text('main · b86d60b'), findsOneWidget);
    expect(find.text('fix/lan-approval · c8fb8aa'), findsOneWidget);
    expect(find.text('Nightly end-to-end'), findsOneWidget);
    expect(find.text('took 5m 12s'), findsOneWidget);
    expect(find.text('not started'), findsOneWidget);
    expect(find.text('Failed'), findsNWidgets(2));
    await _shot(tester, '12-ci-runs');
    await tester.tap(find.text('Mobile'));
    await _settle(tester);
    expect(copied, ['https://github.com/acme/scribe/actions/runs/102']);
    expect(find.text('Copied the link to Mobile.'), findsOneWidget);
    // A run the computer stops showing leaves the open sheet as it goes.
    link
      ..project = ProjectView(
        revision: BigInt.two,
        ci: [sampleProject().ci.last],
        board: sampleProject().board,
      )
      ..report(null);
    await _settle(tester);
    expect(find.text('main · b86d60b'), findsNothing);
    expect(
      find.text('CI failed  fix/lan-approval', findRichText: true),
      findsOneWidget,
    );
    await tester.binding.handlePopRoute();
    await _settle(tester);
    expect(find.text('CI runs'), findsNothing);
    // With no runs showing, the board has the line and says all of it.
    link
      ..project = ProjectView(
        revision: BigInt.zero,
        ci: const [],
        board: sampleProject().board,
      )
      ..report(null);
    await _settle(tester);
    expect(find.byKey(const ValueKey('project-ci')), findsNothing);
    expect(
      find.text(
        'Beads  2 in progress · 4 ready · 1 blocked',
        findRichText: true,
      ),
      findsOneWidget,
    );

    // The board opens on the work under way, one lane at a time.
    await tester.tap(find.byKey(const ValueKey('project-board')));
    await _settle(tester);
    expect(link.boardOpen, isTrue);
    expect(find.byType(LaneEntry), findsNWidgets(5));
    expect(find.text('240'), findsOneWidget);
    expect(
      find.text('Show the CI run bar and the Beads board on the phone'),
      findsOneWidget,
    );
    expect(find.text('scribe-8wnk.14 · P1 · 3d'), findsOneWidget);
    expect(find.text('Publish the phone app to the stores'), findsNothing);
    await _shot(tester, '13-board');
    await tester.tap(find.byKey(const ValueKey('lane-blocked')));
    await _settle(tester);
    expect(find.text('2 blockers'), findsOneWidget);
    // An issue opens to what it waits on: a blocker on the board by name,
    // one that is not by its id alone.
    await tester.tap(find.byKey(const ValueKey('issue-scribe-8wnk.9')));
    await _settle(tester);
    expect(find.text('Android-first mobile session client'), findsOneWidget);
    expect(
      find.text(
        'scribe-8wnk.3 · Ready\nResolve mobile distribution and licensing',
      ),
      findsOneWidget,
    );
    expect(find.text('scribe-elsewhere'), findsOneWidget);
    await _shot(tester, '14-issue');
    await tester.tap(find.byKey(const ValueKey('copy-issue-id')));
    await _settle(tester);
    expect(copied.last, 'scribe-8wnk.9');
    expect(find.byKey(const ValueKey('copy-issue-id')), findsNothing);
    // A lane holding more than it carries says how much is showing.
    await tester.tap(find.byKey(const ValueKey('lane-done')));
    await _settle(tester);
    expect(find.text('Showing the first 2 of 240.'), findsOneWidget);
    expect(find.text('2 blockers'), findsNothing);

    // Back returns to the session, which the board never left.
    await tester.tap(find.byTooltip('Back').last);
    await _settle(tester);
    expect(link.boardOpen, isFalse);
    expect(link.selected, isNotNull);
    expect(find.byType(BoardScreen), findsNothing);
    expect(find.text('Take control'), findsOneWidget);
    // And a computer that is left takes the board with it.
    link.openBoard();
    await _settle(tester);
    expect(find.byType(BoardScreen), findsOneWidget);
    link.leaveHost();
    await _settle(tester);
    expect(find.byType(BoardScreen), findsNothing);
    expect(link.boardOpen, isFalse);
    expect(link.project, isNull);
  });

  testWidgets('a board whose later read failed stays and says so', (
    tester,
  ) async {
    final link = _staged();
    addTearDown(link.dispose);
    _connect(link);
    _open(link, control: false);
    link
      ..project = ProjectView(
        revision: BigInt.one,
        ci: const [],
        board: BoardHeadView(
          revision: BigInt.two,
          totals: sampleProject().board!.totals,
          problem: 'bd timed out',
        ),
      )
      ..lanes = sampleLanes();
    await _pump(tester, link);
    // With no runs the board has the bar to itself.
    expect(find.byKey(const ValueKey('project-ci')), findsNothing);
    await tester.tap(find.byKey(const ValueKey('project-board')));
    await _settle(tester);
    expect(
      find.text('This is the last board the computer could read. bd timed out'),
      findsOneWidget,
    );
    expect(find.byType(LaneEntry), findsNWidgets(5));
    // So does one whose computer went away.
    link
      ..staged = false
      ..report(null);
    await _settle(tester);
    expect(
      find.text('Not connected. This is the last board received.'),
      findsOneWidget,
    );
    expect(find.byType(LaneEntry), findsNWidgets(5));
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
    _open(link, control: false);
    link
      ..project = sampleProject()
      ..lanes = sampleLanes()
      ..report(null);
    await _settle(tester);
    expect(tester.takeException(), isNull);
    await _shot(tester, '9-small-large-text');
    link.openBoard();
    await _settle(tester);
    expect(tester.takeException(), isNull);
    await squeeze();
    link.closeBoard();
    await _settle(tester);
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

  testWidgets('every screen survives the largest text an iPhone offers', (
    tester,
  ) async {
    tester.platformDispatcher.textScaleFactorTestValue = 3.12;
    final link = _staged();
    addTearDown(link.dispose);
    await _pump(tester, link, size: const Size(402, 874));
    expect(tester.takeException(), isNull);
    await _shot(tester, '10-largest-text-computers');
    _connect(link);
    link.report(null);
    await _settle(tester);
    expect(tester.takeException(), isNull);
    await _shot(tester, '10-largest-text-windows');
    _open(link, control: false);
    link
      ..project = sampleProject()
      ..lanes = sampleLanes()
      ..report(null);
    await _settle(tester);
    expect(tester.takeException(), isNull);
    link.openBoard();
    await _settle(tester);
    expect(tester.takeException(), isNull);
    await _shot(tester, '10-largest-text-board');
    link.closeBoard();
    await _settle(tester);
    link
      ..control = controllingState
      ..report(null);
    await _settle(tester);
    expect(tester.takeException(), isNull);
    await _shot(tester, '10-largest-text-session');
  });

  testWidgets('a menu of one short row is as wide as its sheet', (
    tester,
  ) async {
    tester.view.devicePixelRatio = 2;
    tester.view.physicalSize = const Size(402, 874) * 2;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(
      MaterialApp(
        home: Builder(
          builder: (context) => TextButton(
            onPressed: () => menuSheet(context, const [MenuRow('One')]),
            child: const Text('open'),
          ),
        ),
      ),
    );
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    expect(tester.getSize(find.byType(MenuRow)).width, 402);
  });
}
