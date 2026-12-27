import 'dart:async';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/device.dart';
import 'package:scribe_mobile/src/rust/api/simple.dart';

/// A phone for tests: it keeps what is saved in memory and answers as told.
class FakeDevice extends DeviceApi {
  Uint8List? state;

  /// When set, storage refuses with this.
  PlatformException? refusal;
  List<HostAdvert> hosts = const [];

  /// When set, a search of the network refuses with this.
  PlatformException? searchRefusal;

  /// What the last search of the network asked for.
  (String, int, int)? searched;
  var vpn = true;

  @override
  Future<Uint8List?> loadState() async {
    if (refusal != null) throw refusal!;
    return state;
  }

  @override
  Future<void> saveState(Uint8List state) async {
    if (refusal != null) throw refusal!;
    this.state = state;
  }

  @override
  Future<List<HostAdvert>> discoverHosts(
    String serviceType,
    int windowMs,
    int limit,
  ) async {
    searched = (serviceType, windowMs, limit);
    if (searchRefusal != null) throw searchRefusal!;
    return hosts;
  }

  @override
  Future<bool> vpnActive() async => vpn;

  @override
  Future<AppVersion> appVersion() async =>
      AppVersion(name: '0.2.5', code: 2005);

  @override
  Future<String> deviceName() async => 'Test phone';
}

/// Android's installer for tests: it records the file it was handed.
class FakeInstaller extends UpdateApi {
  List<int>? handed;

  /// When set, the install fails with this.
  PlatformException? refusal;

  @override
  Future<void> installUpdate(String path) async {
    handed = File(path).readAsBytesSync();
    if (refusal != null) throw refusal!;
  }
}

/// A computer for tests, dialled without the bridge. Hand [dial] to a
/// `Connection`: each dial takes the next of [answers], the link to hand
/// over or the [Failure] to refuse with, and a dial with none left is refused
/// as a computer that is not there.
class FakeHost {
  final answers = <Object>[];

  /// How many dials were made.
  var dials = 0;

  Dial dial() => _FakeDial(this);
}

class _FakeDial implements Dial {
  _FakeDial(this._host);

  final FakeHost _host;

  Future<RemoteSession> _answer() async {
    _host.dials++;
    final answer = _host.answers.isEmpty
        ? const Failure(code: FailureCode.connection, message: 'Nothing there.')
        : _host.answers.removeAt(0);
    if (answer is RemoteSession) return answer;
    throw answer;
  }

  @override
  Future<RemoteSession> connect({required ConnectionOptions options}) =>
      _answer();

  @override
  Future<RemoteSession> connectDemo() => _answer();

  @override
  void cancel() {}

  @override
  void dispose() => isDisposed = true;

  @override
  bool isDisposed = false;
}

/// One link to a [FakeHost]: it answers every request from what a test set,
/// and fails the requests a test names.
class FakeRemote implements RemoteSession {
  FakeRemote({this.rows = const [], this.screen});

  /// The sessions the computer lists.
  List<SessionRow> rows;

  /// What a read of the open session answers.
  DisplayFrame? screen;

  /// Requests that fail, by method name, each with what it throws.
  final failing = <String, Object>{};

  /// Every request made, by method name, in order.
  final asked = <String>[];

  /// The text and keys sent, in order.
  final sent = <String>[];

  /// While set, a send waits on it, as one still crossing the link does.
  Completer<void>? held;

  /// Requests the computer has not answered yet, by method name. `attach`,
  /// `frame`, `releaseControl` and `sessions` wait on theirs.
  final unanswered = <String, Completer<void>>{};

  void _ask(String request) {
    asked.add(request);
    final failure = failing[request];
    if (failure != null) throw failure;
  }

  Future<void> _send(String request, String what) async {
    _ask(request);
    await held?.future;
    sent.add(what);
  }

  @override
  Future<List<SessionRow>> sessions() async {
    _ask('sessions');
    await unanswered['sessions']?.future;
    return rows;
  }

  @override
  Future<void> attach({required String sessionId}) async {
    _ask('attach');
    await unanswered['attach']?.future;
  }

  @override
  Future<void> detach() async => _ask('detach');

  @override
  Future<DisplayFrame?> frame({
    required int historyOffset,
    required bool force,
    BigInt? knownRevision,
    required List<String> knownKeys,
  }) async {
    _ask('frame');
    await unanswered['frame']?.future;
    return screen;
  }

  @override
  Future<ControlState> takeControl() async {
    _ask('takeControl');
    return controllingState;
  }

  @override
  Future<ControlState> releaseControl() async {
    _ask('releaseControl');
    await unanswered['releaseControl']?.future;
    return viewing;
  }

  @override
  Future<void> resize({required int columns, required int rows}) async =>
      _ask('resize');

  @override
  Future<void> sendText({required String text, required bool submit}) =>
      _send('sendText', submit ? '$text\n' : text);

  @override
  Future<void> sendPaste({required String text}) => _send('sendPaste', text);

  @override
  Future<void> sendKey({required TerminalKey key, required Held held}) =>
      _send('sendKey', key.name);

  @override
  Future<void> sendChord({required String character, required Held held}) =>
      _send('sendChord', character);

  @override
  Future<void> sendWheel({
    required int column,
    required int row,
    required bool up,
  }) => _send('sendWheel', up ? 'up' : 'down');

  @override
  bool layoutAvailable() => false;

  @override
  Future<List<WindowView>?> windows({required bool force}) async {
    _ask('windows');
    return null;
  }

  @override
  Future<List<PanePreview>> previews({required List<String> sessionIds}) async {
    _ask('previews');
    return const [];
  }

  /// Whether the computer says what a workspace's project shows.
  var describesProjects = false;

  @override
  bool projectAvailable() => describesProjects;

  @override
  Future<ProjectView?> project({
    required String workspaceId,
    BigInt? known,
  }) async {
    _ask('project');
    return null;
  }

  @override
  Future<BoardView?> board({required String workspaceId, BigInt? known}) async {
    _ask('board');
    return null;
  }

  @override
  void close() => asked.add('close');

  @override
  void dispose() => isDisposed = true;

  @override
  bool isDisposed = false;
}

/// Stand a fresh test phone in for the real one, until the test ends.
FakeDevice fakeDevice() {
  final real = device;
  final fake = FakeDevice();
  device = fake;
  addTearDown(() => device = real);
  return fake;
}

/// Load the bundled faces; without them every glyph is a test-font box.
Future<void> loadFonts() async {
  for (final (family, files) in const [
    ('IBMPlexSans', ['IBMPlexSans-Regular', 'IBMPlexSans-Medium']),
    (
      'JetBrainsMono',
      [
        'JetBrainsMono-Regular',
        'JetBrainsMono-Bold',
        'JetBrainsMono-Italic',
        'JetBrainsMono-BoldItalic',
      ],
    ),
  ]) {
    final loader = FontLoader(family);
    for (final file in files) {
      loader.addFont(
        File('assets/fonts/$file.ttf')
            .readAsBytes()
            .then((bytes) => ByteData.sublistView(bytes)),
      );
    }
    await loader.load();
  }
}

const viewing = ControlState(
  yours: false,
  canClaim: true,
  pending: false,
  shared: false,
);
const controllingState = ControlState(
  yours: true,
  canClaim: false,
  pending: false,
  shared: false,
);

/// What a computer set to share reports: typing with nothing to take.
const sharingState = ControlState(
  yours: false,
  canClaim: false,
  pending: false,
  shared: true,
);

/// A frame showing [lines]; `{g}`, `{a}`, `{q}` and `{w}` switch colour.
DisplayFrame frameOf(
  List<String> lines, {
  required int columns,
  required int rows,
  ControlState control = viewing,
  int history = 0,
  bool wheel = false,
  int historyOffset = 0,
  (int, int)? cursor,
}) {
  const colors = {
    'w': 0xffe6e8ed,
    'q': 0xff7d838d,
    'g': 0xff8fd6a4,
    'a': 0xffd7a65a,
    'b': 0xff6e8bff,
  };
  final count = columns * rows;
  final text = List.filled(count, ' ');
  final foreground = Uint32List(count)..fillRange(0, count, colors['w']!);
  final first = rows - lines.length;
  for (var line = 0; line < lines.length; line++) {
    var color = colors['w']!, column = 0;
    final runes = lines[line].runes.toList();
    for (var index = 0; index < runes.length && column < columns; index++) {
      if (runes[index] == 0x7b &&
          index + 2 < runes.length &&
          runes[index + 2] == 0x7d) {
        color = colors[String.fromCharCode(runes[index + 1])] ?? color;
        index += 2;
        continue;
      }
      final cell = (first + line) * columns + column++;
      if (first + line < 0) continue;
      text[cell] = String.fromCharCode(runes[index]);
      foreground[cell] = color;
    }
  }
  return DisplayFrame(
    control: control,
    columns: columns,
    rows: rows,
    text: text,
    foreground: foreground,
    background: Uint32List(count)..fillRange(0, count, 0xff101216),
    styles: Uint16List(count),
    underlines: Uint8List(count),
    cursorColumn: cursor?.$1 ?? 0,
    cursorRow: cursor?.$2 ?? 0,
    cursorVisible: cursor != null,
    historyOffset: historyOffset,
    availableHistory: history,
    wheel: wheel,
  );
}

const agentScreen = [
  r'{q}$ git status --short',
  ' M crates/scribe-server/src/ipc_server.rs',
  ' M crates/scribe-client/src/lan.rs',
  ' M lat.md/server.md',
  '',
  '> fix the approval prompt staying on other windows',
  '',
  '● The server never tells the other windows the request',
  '  ended. I\'ll add a withdrawal message and gate it on a',
  '  capability so older clients are skipped.',
  '',
  '{g}● Update(crates/scribe-server/src/ipc_server.rs)',
  '{q}  ⎿  Updated with 31 additions and 12 removals',
  '',
  '● I\'ll run the new withdrawal test before committing.',
  '',
  '{g}● Bash(cargo test -p scribe-server an_ended_lan)',
  '{q}  ⎿  Running…',
  '',
  '{a}╭──────────────────────────────────────────────────────╮',
  '{a}│{w} Bash command                                         {a}│',
  '{a}│                                                      │',
  '{a}│{w}   cargo test -p scribe-server an_ended_lan           {a}│',
  '{a}│{q}   Run the new approval withdrawal test               {a}│',
  '{a}│                                                      │',
  '{a}│{w} Do you want to proceed?                              {a}│',
  '{a}│{b} ❯ 1. Yes                                             {a}│',
  '{a}│{w}   2. Yes, and don\'t ask again for cargo test         {a}│',
  '{a}│{w}   3. No, and tell Claude what to do differently      {a}│',
  '{a}╰──────────────────────────────────────────────────────╯',
];

const sampleSessions = [
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000001',
    title: 'claude · LAN approval fix',
    workspaceId: 'ws-scribe',
    workspace: 'scribe',
    cwd: '/home/mamba/work/scribe',
    state: AgentState.permissionPrompt,
  ),
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000002',
    title: 'codex · release notes',
    workspaceId: 'ws-quill',
    workspace: 'quill',
    cwd: '/home/mamba/work/quill',
    state: AgentState.waitingForInput,
  ),
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000003',
    title: 'claude · mobile redesign',
    workspaceId: 'ws-scribe',
    workspace: 'scribe',
    cwd: '/home/mamba/work/scribe/apps/mobile',
    state: AgentState.processing,
  ),
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000004',
    title: 'zsh',
    workspaceId: 'ws-scribe',
    workspace: 'scribe',
    cwd: '/home/mamba/work/scribe',
  ),
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000005',
    title: 'pi · beads triage',
    workspaceId: 'ws-scribe',
    workspace: 'scribe',
    cwd: '/home/mamba/work/scribe',
    state: AgentState.waitingForBackground,
  ),
  SessionRow(
    id: '9f8e7d6c-0000-4000-8000-000000000006',
    title: 'zsh',
    workspaceId: 'ws-quill',
    workspace: 'quill',
    cwd: '/home/mamba/work/quill',
  ),
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000007',
    title: 'claude · indexer',
    workspaceId: 'ws-quill',
    workspace: 'quill',
    cwd: '/home/mamba/work/quill/crates/index',
    state: AgentState.idlePrompt,
  ),
];

PaneView _pane(
  int session, {
  double left = 0,
  double top = 0,
  double width = 1,
  double height = 1,
  int columns = 132,
  int rows = 41,
}) => PaneView(
  sessionId: sampleSessions[session].id,
  columns: columns,
  rows: rows,
  left: left,
  top: top,
  width: width,
  height: height,
);

/// Two windows: one split between two workspaces, with a tab whose panes are
/// split three ways, and one holding a single shell.
final sampleWindows = [
  WindowView(
    id: 'window-a',
    aspect: 1.7,
    workspaces: [
      WorkspaceView(
        id: 'ws-scribe',
        name: 'scribe',
        accent: 0xffa78bfa,
        left: 0,
        top: 0,
        width: .62,
        height: 1,
        activeTab: 0,
        tabs: [
          TabView(
            panes: [
              _pane(0, width: .58, columns: 76),
              _pane(
                3,
                left: .58,
                width: .42,
                height: .5,
                columns: 55,
                rows: 20,
              ),
              _pane(
                4,
                left: .58,
                top: .5,
                width: .42,
                height: .5,
                columns: 55,
                rows: 20,
              ),
            ],
          ),
          TabView(panes: [_pane(2)]),
        ],
      ),
      WorkspaceView(
        id: 'ws-quill',
        name: 'quill',
        accent: 0xff5fc48c,
        left: .62,
        top: 0,
        width: .38,
        height: 1,
        activeTab: 0,
        tabs: [
          TabView(panes: [_pane(1, columns: 80)]),
          TabView(panes: [_pane(6, columns: 80)]),
        ],
      ),
    ],
  ),
  WindowView(
    id: 'window-b',
    aspect: 1.5,
    workspaces: [
      WorkspaceView(
        id: 'ws-quill-2',
        name: 'quill',
        accent: 0xff5fc48c,
        left: 0,
        top: 0,
        width: 1,
        height: 1,
        activeTab: 0,
        tabs: [
          TabView(panes: [_pane(5, columns: 100, rows: 30)]),
        ],
      ),
    ],
  ),
];

const shellScreen = [
  r'{q}~/work/scribe {g}main{w} $ just test',
  '   Compiling scribe-server v0.31.0',
  '   Compiling scribe-client v0.31.0',
  '{g}    Finished{w} `test` profile in 48.21s',
  '     Running unittests src/lib.rs',
  '',
  'running 457 tests',
  '{g}test result: ok.{w} 457 passed; 0 failed',
  '',
  r'{q}~/work/scribe {g}main{w} $ ',
];

/// A screen for every sample session, sized to the pane showing it.
Map<String, DisplayFrame> samplePreviews() => {
  for (final window in sampleWindows)
    for (final workspace in window.workspaces)
      for (final tab in workspace.tabs)
        for (final pane in tab.panes)
          pane.sessionId: frameOf(
            sampleSessions
                        .firstWhere((item) => item.id == pane.sessionId)
                        .state ==
                    null
                ? shellScreen
                : agentScreen,
            columns: pane.columns,
            rows: pane.rows,
          ),
};

/// A window like a real working one: nine workspaces in a three by three
/// grid, between one and six tabs each.
({WindowView window, List<SessionRow> sessions}) denseWindow() {
  const names = [
    'nasha-lab',
    'roasted',
    'quill',
    'cue',
    'proper-pi-extensions',
    'writer',
    'scribe',
    'glu',
    'temet',
  ];
  const tabs = [5, 2, 3, 1, 1, 1, 2, 2, 6];
  const states = [
    AgentState.waitingForInput,
    null,
    AgentState.processing,
    AgentState.idlePrompt,
    null,
    AgentState.waitingForBackground,
  ];
  const accents = [0xffa78bfa, 0xff5fc48c, 0xffe9b44c, 0xff6e8bff];
  final sessions = <SessionRow>[];
  final workspaces = <WorkspaceView>[];
  for (final (index, name) in names.indexed) {
    final ids = <String>[];
    for (var tab = 0; tab < tabs[index]; tab++) {
      final id = 'dense-$index-$tab';
      final state = states[(index + tab) % states.length];
      ids.add(id);
      sessions.add(
        SessionRow(
          id: id,
          workspaceId: 'dense-ws-$index',
          title: state == null ? '~/work/$name' : 'π - $name task ${tab + 1}',
          workspace: name,
          cwd: '/home/mamba/work/$name',
          state: state,
        ),
      );
    }
    workspaces.add(
      WorkspaceView(
        id: 'dense-ws-$index',
        name: name,
        accent: accents[index % accents.length],
        left: (index % 3) / 3,
        top: (index ~/ 3) / 3,
        width: 1 / 3,
        height: 1 / 3,
        activeTab: 0,
        tabs: [
          for (final id in ids)
            TabView(
              panes: [
                PaneView(
                  sessionId: id,
                  columns: 104,
                  rows: 22,
                  left: 0,
                  top: 0,
                  width: 1,
                  height: 1,
                ),
              ],
            ),
        ],
      ),
    );
  }
  return (
    window: WindowView(
      id: 'window-dense',
      aspect: 1.78,
      workspaces: workspaces,
    ),
    sessions: sessions,
  );
}

/// What the first sample session's project shows: a push still running
/// beside one that failed, and a board with something in every lane.
ProjectView sampleProject() {
  final now = DateTime.now().millisecondsSinceEpoch ~/ 1000;
  WorkflowView run(
    int id,
    String name,
    RunState state, {
    int? started,
    int? updated,
  }) => WorkflowView(
    name: name,
    state: state,
    startedAt: started,
    updatedAt: updated,
    link: 'https://github.com/acme/scribe/actions/runs/$id',
  );
  return ProjectView(
    revision: BigInt.one,
    ci: [
      CiHeadView(
        branch: 'main',
        sha: 'b86d60b',
        state: RunState.running,
        stale: false,
        workflows: [
          run(101, 'CI', RunState.passed, started: 1000, updated: 1312),
          run(102, 'Mobile', RunState.running, started: now - 140),
          run(103, 'Nightly end-to-end', RunState.queued),
        ],
      ),
      CiHeadView(
        branch: 'fix/lan-approval',
        sha: 'c8fb8aa',
        state: RunState.failed,
        stale: false,
        workflows: [run(99, 'CI', RunState.failed, started: 400, updated: 642)],
      ),
    ],
    board: BoardHeadView(
      revision: BigInt.two,
      totals: const BoardTotals(
        backlog: 12,
        ready: 4,
        inProgress: 2,
        blocked: 1,
        done: 240,
      ),
    ),
  );
}

/// The issues of that board. Done holds more than it carries, as a real
/// board's does once enough has been closed.
List<LaneView> sampleLanes() {
  final changed = DateTime.now().toUtc().subtract(const Duration(days: 3));
  IssueView issue(
    String id,
    String title, {
    int priority = 2,
    List<String> blockers = const [],
    String? epic,
  }) => IssueView(
    id: id,
    title: title,
    priority: priority,
    blockers: blockers,
    epic: epic,
    updatedAt: changed.toIso8601String(),
  );
  const mobile = 'Android-first mobile session client';
  return [
    LaneView(
      queue: BoardQueue.backlog,
      total: 12,
      issues: [
        issue('scribe-4q1', 'Tablet layout with two panes', priority: 3),
        issue('scribe-7ma', 'Let a key row be rearranged', priority: 4),
      ],
    ),
    LaneView(
      queue: BoardQueue.ready,
      total: 4,
      issues: [
        issue(
          'scribe-8wnk.3',
          'Resolve mobile distribution and licensing',
          priority: 1,
          epic: mobile,
        ),
        issue(
          'scribe-8wnk.11',
          '[bug] Diagnose intermittent Flutter integration startup stalls',
          epic: mobile,
        ),
        issue('scribe-2c9', 'Show a pane title for a lone pane'),
        issue('scribe-5dd', 'Document the remote access settings'),
      ],
    ),
    LaneView(
      queue: BoardQueue.inProgress,
      total: 2,
      issues: [
        issue(
          'scribe-8wnk.14',
          'Show the CI run bar and the Beads board on the phone',
          priority: 1,
          epic: mobile,
        ),
        issue('scribe-9af', 'Fix the approval prompt staying on other windows'),
      ],
    ),
    LaneView(
      queue: BoardQueue.blocked,
      total: 1,
      issues: [
        issue(
          'scribe-8wnk.9',
          'Publish the phone app to the stores',
          priority: 1,
          blockers: ['scribe-8wnk.3', 'scribe-elsewhere'],
          epic: mobile,
        ),
      ],
    ),
    LaneView(
      queue: BoardQueue.done,
      total: 240,
      issues: [
        issue('scribe-8wnk.1', 'Add a demo computer to the phone app'),
        issue('scribe-8wnk.2', 'Let the released Android app update itself'),
      ],
    ),
  ];
}
