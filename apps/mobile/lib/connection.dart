import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import 'device.dart';
import 'keys.dart';
import 'src/rust/api/simple.dart';
import 'storage.dart';
import 'terminal_view.dart';

/// The demo computer: sample sessions that run inside the app, for trying
/// every screen with no computer to hand. It is known by being this object.
/// It is never saved and has no address, key or approval: nothing is dialled.
const demoHost = SavedHost(
  address: 'demo',
  port: 1,
  tailnet: false,
  name: 'Demo computer',
);

/// A host an explicit local-network search found, before it is trusted.
typedef FoundHost = ({String name, SavedHost host});

/// Owns the one live link: saved hosts, the dial, the session list, the
/// attached session's frames, control and the ordered input queue. Screens
/// listen to it and never talk to the bridge themselves.
class Connection extends ChangeNotifier with WidgetsBindingObserver {
  /// [dial] makes the dialer of each attempt. A test hands in one that
  /// answers as told, which is how a failing link is reached without one.
  Connection({Dial Function() dial = Dial.new}) : _newDial = dial {
    WidgetsBinding.instance.addObserver(this);
  }

  final Dial Function() _newDial;

  final saved = SavedState();

  /// Asks the user to compare an unknown host's fingerprint. Declining, or
  /// having nobody to ask, never trusts the host.
  Future<bool> Function(SavedHost host, String fingerprint)? confirmHost;

  ControlState? control;
  String? get deliveryWarning {
    if (_unconfirmedSessions.isEmpty && _interruptedInput.isEmpty) return null;
    final sessions = {
      ..._unconfirmedSessions,
      for (final session in _interruptedInput.values) session.id: session.title,
    };
    return 'Input to ${sessions.values.join(', ')} may not have arrived. '
        'Check ${sessions.length == 1 ? 'that session' : 'those sessions'} before sending again.';
  }

  String? error;
  String status = 'Loading saved computers';
  SavedHost? host;
  SessionRow? selected;
  List<SessionRow> sessions = [];

  /// The host's windows as it lays them out; empty on a host too old to say.
  List<WindowView> windows = [];

  /// The workspace this phone shows of each window, by window id. A window
  /// not listed shows its first.
  final shownWorkspaces = <String, String>{};

  /// The tab this phone shows in each workspace, by workspace id. A
  /// workspace not listed shows the tab that is active on the host. Choosing
  /// one here never changes the host.
  final shownTabs = <String, int>{};

  /// Current screens of the sessions some screen asked to see, by session
  /// id. Listen to [previewsChanged]; the map itself is replaced in place.
  final previews = <String, DisplayFrame>{};
  final previewsChanged = ValueNotifier(0);
  // Hosts the last local-network search found; null before any search.
  List<FoundHost>? found;
  bool searching = false;
  bool busy = false;
  bool storageReady = false;
  SceneImages? images;

  /// What the project of the open session's workspace shows beside its
  /// terminal: its CI runs and what its issue board holds. Null until the
  /// computer says, and always on one too old to say. It belongs to the
  /// workspace, so another session of the same one finds it still here.
  ProjectView? project;

  /// The board's issues, lane by lane. Empty until they arrive, and where
  /// the project has no board.
  List<LaneView> lanes = const [];

  /// Whether the board is on screen, above the session it belongs to.
  bool get boardOpen => _boardOpen;

  /// Terminal text size, kept while moving between sessions.
  double fontSize = 13;

  /// The viewport listens to this, so a frame that changes only terminal
  /// content repaints the terminal without rebuilding the rest of the screen.
  final frameView = ValueNotifier<DisplayFrame?>(null);
  DisplayFrame? get frame => frameView.value;

  /// Whether a link to [host] is up right now.
  bool get online => _remote != null || staged;

  /// Lets a test show connected screens without a host to connect to.
  @visibleForTesting
  bool staged = false;

  /// Whether the host describes its windows. An older one only lists
  /// sessions, and the picker falls back to that list.
  bool get layoutAvailable =>
      _remote?.layoutAvailable() ?? (staged && windows.isNotEmpty);

  /// Whether a dropped link is waiting out its backoff before redialling.
  bool get retrying => _retrying;

  /// The last screen is stale until a fresh read restores input readiness.
  bool get waitingForFrame => _frameRetries != 0;

  /// This phone holds the session's input; the computer's typing is refused.
  bool get controlling => online && control?.yours == true;

  /// The computer shares the session: both type and nothing is taken.
  bool get sharing => online && control?.shared == true;

  /// Whether typing reaches the session, by either route.
  bool get canType => controlling || sharing;

  static bool _types(ControlState? control) =>
      control?.yours == true || control?.shared == true;

  /// Latched Ctrl/Alt bits. An armed bit applies to the next stroke only; a
  /// locked one stays until tapped off.
  int get mods => _mods;
  int get lockedMods => _locked;

  /// Rows scrolled back from live output.
  int get offset => _offset;

  // Writes awaiting a reply, including those whose session was left.
  final _pendingInput = <Object, SessionRow>{};
  // A close warns provisionally until the bridge says what was sent.
  final _interruptedInput = <Object, SessionRow>{};
  final _unconfirmedSessions = <String, String>{};
  // Key strokes waiting for the link, sent strictly in order.
  final _strokes = <Stroke>[];
  bool _draining = false;
  Future<void>? _drained;
  int _inputGeneration = 0;
  int _mods = 0;
  int _locked = 0;
  bool _foreground = true;
  bool _polling = false;
  bool _forceFrame = true;
  bool _retrying = false;
  bool _disposed = false;
  int _generation = 0;
  int _offset = 0;
  int _retries = 0;
  int _frameRetries = 0;
  bool _accessDenied = false;
  Dial? _dial;
  RemoteSession? _remote;
  // The next read of the open session's screen, and nothing else.
  Timer? _timer;
  // The wait before a dropped link is redialled. It is a handle of its own:
  // the screen left up while it runs still scrolls, which re-reads the screen.
  Timer? _retryTimer;
  Timer? _listTimer;
  Timer? _projectTimer;
  bool _boardOpen = false;
  // The workspace [project] and [lanes] are of, the revision the lanes are,
  // and when the computer was last asked for them.
  String? _projectWorkspace;
  BigInt? _lanesRevision;
  DateTime? _boardAsked;
  // Which sessions each screen wants previews of, and whether a refresh is
  // running or owed.
  final _wanted = <Object, Set<String>>{};
  bool _watching = false;
  bool _watchAgain = false;

  void _set(VoidCallback change) {
    if (_disposed) return;
    change();
    notifyListeners();
  }

  set _frame(DisplayFrame? value) => frameView.value = value;

  Future<void> load() async {
    try {
      await saved.load();
      _set(() {
        storageReady = true;
        status = 'Choose a computer';
      });
    } on PlatformException catch (failure) {
      _set(() => error = deviceProblem(failure));
    } on FormatException catch (failure) {
      _set(() => error = failure.message);
    }
  }

  void _cancelConnection() {
    _interruptedInput.addAll(_pendingInput);
    _pendingInput.clear();
    _resetInput();
    _generation++;
    _timer?.cancel();
    _retryTimer?.cancel();
    _listTimer?.cancel();
    _projectTimer?.cancel();
    _retrying = false;
    _frameRetries = 0;
    _dial?.cancel();
    _dial?.dispose();
    _dial = null;
    _remote?.close();
    _remote?.dispose();
    _remote = null;
    _polling = false;
    busy = false;
    control = null;
  }

  void _resetInput() {
    _inputGeneration++;
    _draining = false;
    _drained = null;
    _strokes.clear();
    _mods = 0;
    _locked = 0;
  }

  void _dropFrame() {
    _frame = null;
    images?.dispose();
    images = null;
  }

  /// Drop what a workspace's project showed, for [workspace] or for none.
  void _forgetProject([String? workspace]) {
    _projectTimer?.cancel();
    project = null;
    lanes = const [];
    _projectWorkspace = workspace;
    _lanesRevision = null;
    _boardAsked = null;
    _boardOpen = false;
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.hidden ||
        state == AppLifecycleState.paused ||
        state == AppLifecycleState.detached) {
      _foreground = false;
      _cancelConnection();
      _set(() => status = 'Disconnected while in the background');
    } else if (state == AppLifecycleState.resumed) {
      final wasBackground = !_foreground;
      _foreground = true;
      if (wasBackground &&
          !_accessDenied &&
          host != null &&
          (storageReady || identical(host, demoHost))) {
        unawaited(connect(host!, resume: true));
      }
    }
  }

  Future<Credential> _credential() async {
    if (saved.credential != null) return saved.credential!;
    final credential = await newCredential();
    saved.credential = credential;
    var stored = false;
    try {
      await saved.save();
      stored = true;
    } finally {
      if (!stored) saved.credential = null;
    }
    return credential;
  }

  Future<void> connect(SavedHost target, {bool resume = false}) async {
    // The demo keeps nothing on the phone, so it needs no storage either.
    final demo = identical(target, demoHost);
    if ((!storageReady && !demo) || !_foreground || _disposed) return;
    final reopen = resume ? selected : null;
    _accessDenied = false;
    _cancelConnection();
    final generation = _generation;
    _set(() {
      busy = true;
      error = null;
      host = target;
      selected = reopen;
      status = 'Connecting to ${target.label}';
      if (!resume) {
        _dropFrame();
        _forgetProject();
        sessions = [];
        windows = [];
        shownWorkspaces.clear();
        shownTabs.clear();
        previews.clear();
        _offset = 0;
        _retries = 0;
      }
    });
    try {
      if (target.tailnet && !await device.vpnActive()) {
        throw PlatformException(
          code: 'vpn',
          // Only Android's Tailscale can leave single apps out of the VPN.
          message: defaultTargetPlatform == TargetPlatform.android
              ? 'Turn on Tailscale and include Scribe in its VPN routing.'
              : 'Turn on Tailscale to reach this computer.',
        );
      }
      final credential = demo ? null : await _credential();
      final name = demo ? '' : await device.deviceName();
      if (_disposed || generation != _generation || !_foreground) return;
      final dial = _newDial();
      _dial = dial;
      _set(() {
        status = demo
            ? 'Opening the demo computer'
            : 'Authenticating. Approve $thisDevice on ${target.label} if it asks.';
      });
      final remote = demo
          ? await dial.connectDemo()
          : await dial.connect(
              options: ConnectionOptions(
                host: target.address,
                port: target.port,
                tailnet: target.tailnet,
                credential: credential,
                fingerprint: target.pin,
                deviceName: name,
              ),
            );
      if (_disposed || generation != _generation || !_foreground) {
        remote.close();
        remote.dispose();
        return;
      }
      _remote = remote;
      final rows = await remote.sessions();
      final layout = remote.layoutAvailable()
          ? await remote.windows(force: true)
          : null;
      if (_disposed || generation != _generation) return;
      if (!demo) await saved.remember(target);
      if (_disposed || generation != _generation) return;
      // The dial has made its link. Holding it no longer is what tells a
      // dial still being made from one that is done.
      dial.dispose();
      _dial = null;
      _set(() {
        sessions = rows;
        windows = layout ?? [];
        status = 'Connected';
        busy = false;
        _retries = 0;
      });
      _watchSessions(remote, soon: true);
      if (reopen != null) {
        final matching = rows.where((session) => session.id == reopen.id);
        if (matching.isEmpty) {
          _set(() {
            selected = null;
            _dropFrame();
            _forgetProject();
            error = _sessionEnded;
          });
        } else {
          await open(matching.first);
        }
      }
    } on Failure catch (failure) {
      if (_disposed || generation != _generation) return;
      _closeRemote();
      if (failure.code == FailureCode.verifyHost &&
          failure.fingerprint != null) {
        // A computer reached at a new address, over Tailscale after the local
        // network or the other way round, shows the key it was trusted by, and
        // only its holder can: asking again would be asking about nothing new.
        var trusted = saved.knows(failure.fingerprint!);
        if (!trusted) {
          _set(() {
            busy = false;
            status = 'Check this computer\'s identity';
          });
          trusted =
              await confirmHost?.call(target, failure.fingerprint!) ?? false;
        }
        if (_disposed || generation != _generation || !_foreground) return;
        if (trusted) {
          await connect(target.withPin(failure.fingerprint!), resume: resume);
        } else {
          leaveHost();
        }
      } else {
        _accessDenied = failure.code == FailureCode.accessDenied;
        _set(() {
          error = failure.message;
          status = 'Disconnected';
        });
        if (resume) _retry(failure.code);
      }
    } on PlatformException catch (failure) {
      if (!_disposed && generation == _generation) {
        _closeRemote();
        _set(() {
          error = failure.message;
          status = 'Connection unavailable';
        });
      }
    } on FormatException catch (failure) {
      if (!_disposed && generation == _generation) {
        _closeRemote();
        _set(() => error = failure.message);
      }
    } finally {
      if (!_disposed && generation == _generation) {
        _dial?.dispose();
        _dial = null;
        _set(() => busy = false);
      }
    }
  }

  void _closeRemote() {
    _listTimer?.cancel();
    _remote?.close();
    _remote?.dispose();
    _remote = null;
  }

  void _disconnected(Failure failure) {
    _accessDenied = failure.code == FailureCode.accessDenied;
    _cancelConnection();
    _set(() {
      error = failure.message;
      status = 'Disconnected';
    });
    _retry(failure.code);
  }

  /// Keep the session list, the window layout and the previews some screen
  /// asked for current while the link is up.
  void _watchSessions(RemoteSession remote, {bool soon = false}) {
    _listTimer?.cancel();
    _listTimer = Timer(
      soon ? Duration.zero : const Duration(seconds: 2),
      () async {
        if (!identical(remote, _remote) || !_foreground) return;
        _watching = true;
        _watchAgain = false;
        try {
          if (!busy) await _refresh(remote);
        } on Failure catch (failure) {
          if (!identical(remote, _remote)) return;
          _disconnected(failure);
          return;
        } catch (fault, stack) {
          _faulted(fault, stack, current: identical(remote, _remote));
          return;
        } finally {
          _watching = false;
        }
        if (identical(remote, _remote)) {
          _watchSessions(remote, soon: _watchAgain);
        }
      },
    );
  }

  Future<void> _refresh(RemoteSession remote) async {
    final rows = await remote.sessions();
    if (!identical(remote, _remote)) return;
    final current = selected;
    if (!listEquals(rows, sessions)) {
      _set(() {
        sessions = rows;
        if (current != null) {
          selected = rows.firstWhere(
            (row) => row.id == current.id,
            orElse: () => current,
          );
        }
      });
    }
    // An open session needs neither the layout nor anyone's preview.
    if (current != null || !remote.layoutAvailable()) return;
    final layout = await remote.windows(force: false);
    if (!identical(remote, _remote)) return;
    if (layout != null) {
      _set(() => windows = layout);
    }
    final wanted = {for (final ids in _wanted.values) ...ids};
    previews.removeWhere((id, _) => !wanted.contains(id));
    if (wanted.isEmpty) return;
    final changed = await remote.previews(sessionIds: wanted.take(48).toList());
    if (!identical(remote, _remote) || changed.isEmpty) return;
    for (final preview in changed) {
      previews[preview.sessionId] = preview.frame;
    }
    previewsChanged.value++;
  }

  /// A screen says which sessions it is showing previews of. Asking for new
  /// ones fetches them now instead of on the next tick.
  void want(Object screen, Set<String> ids) {
    final before = _wanted[screen];
    if (ids.isEmpty) {
      _wanted.remove(screen);
      return;
    }
    _wanted[screen] = ids;
    if (before != null && before.containsAll(ids)) return;
    final remote = _remote;
    if (remote == null) return;
    if (_watching) {
      _watchAgain = true;
    } else {
      _watchSessions(remote, soon: true);
    }
  }

  /// Show another of a window's workspaces on this phone.
  void showWorkspace(String window, String workspace) =>
      _set(() => shownWorkspaces[window] = workspace);

  /// Show another of a workspace's tabs on this phone.
  void showTab(String workspace, int tab) =>
      _set(() => shownTabs[workspace] = tab);

  Future<void> open(SessionRow session) async {
    final remote = _remote;
    if (remote == null || busy) return;
    final generation = _generation;
    forgetLayouts();
    _set(() {
      busy = true;
      // A project is a workspace's: a session of the same one, or the same
      // session reopened after a dropped link, keeps what it showed.
      if (_projectWorkspace != session.workspaceId) {
        _forgetProject(session.workspaceId);
      }
      // The board is above one session and goes when another is opened.
      if (selected?.id != session.id) _boardOpen = false;
      // Opening a session is looking: the computer is asked for the board
      // again, which is also what finds one that could not be read before.
      _boardAsked = null;
      selected = session;
      _dropFrame();
      _offset = 0;
      error = null;
      status = 'Opening session';
    });
    try {
      await remote.attach(sessionId: session.id);
      if (!_disposed && generation == _generation) {
        _forceFrame = true;
        _set(() => busy = false);
        _watchProject(remote, soon: true);
        await _poll(generation);
      }
    } on Failure catch (failure) {
      if (_disposed || generation != _generation) return;
      if (failure.code == FailureCode.sessionEnded) {
        busy = false;
        await _leaveSession(notice: _sessionEnded);
        return;
      }
      _disconnected(failure);
    } catch (fault, stack) {
      // Left to escape, this would leave the link busy for good: nothing
      // could be opened and the list would stop being read.
      _faulted(fault, stack, current: !_disposed && generation == _generation);
    }
  }

  Future<void> _poll(int generation) async {
    final remote = _remote;
    if (_polling ||
        remote == null ||
        selected == null ||
        !_foreground ||
        generation != _generation) {
      return;
    }
    _polling = true;
    try {
      final next = await remote.frame(
        historyOffset: _offset,
        force: _forceFrame,
        knownRevision: images?.revision,
        knownKeys: images?.keys ?? const [],
      );
      if (_disposed || generation != _generation) return;
      _forceFrame = false;
      _frameRetries = 0;
      _retries = 0;
      if (next != null) {
        final scene = next.scene;
        // Each image is decoded once per revision; later frames reuse the
        // retained textures and carry only images not held yet.
        if (scene != null) {
          await (images ??= SceneImages()).add(scene);
          if (_disposed || generation != _generation) return;
        }
        // Control that turns into sharing loses nothing; only typing that
        // stops altogether is reported.
        final lostControl = _types(control) && !_types(next.control);
        final wasSharing = control?.shared == true;
        final label = controlStatus(next.control);
        final chrome =
            frame == null ||
            lostControl ||
            control != next.control ||
            status != label ||
            frame!.columns != next.columns ||
            frame!.rows != next.rows ||
            frame!.wheel != next.wheel ||
            (scene == null && images != null);
        void apply() {
          if (scene == null) {
            images?.dispose();
            images = null;
          }
          _frame = next;
          if (lostControl) {
            _strokes.clear();
            _mods = 0;
            _locked = 0;
            error = wasSharing
                ? 'The computer stopped sharing. Take control to keep typing.'
                : 'Control ended. Take control again when you are ready.';
          }
          control = next.control;
          status = label;
        }

        // Only a change the surrounding controls show rebuilds the screen.
        if (chrome) {
          _set(apply);
        } else {
          apply();
        }
      }
      _timer = Timer(
        const Duration(milliseconds: 50),
        () => unawaited(_poll(generation)),
      );
    } on Failure catch (failure) {
      if (_disposed || generation != _generation) return;
      if (failure.code == FailureCode.sessionEnded) {
        await _leaveSession(notice: _sessionEnded);
        return;
      }
      if (failure.code == FailureCode.refused) {
        // Only this read was refused: the link still answers.
        await _leaveSession(notice: failure.message);
        return;
      }
      if (failure.code == FailureCode.notReady) {
        // Capture timed out. The host dropped control, not the attachment.
        _resetInput();
        _forceFrame = true;
        control = null;
        if (_frameRetries == _maxRetries) {
          await _leaveSession(notice: failure.message);
          return;
        }
        _timer = Timer(
          _backoff(_frameRetries++),
          () => unawaited(_poll(generation)),
        );
        _set(() => status = 'Waiting for a screen');
        return;
      }
      _disconnected(failure);
    } catch (fault, stack) {
      _faulted(fault, stack, current: !_disposed && generation == _generation);
    } finally {
      if (generation == _generation) _polling = false;
    }
  }

  /// Not an answer from the computer but a fault on this side of the link:
  /// the bridge panicking on generated code older than the Rust it calls,
  /// say. The loop that met it reads nothing more, so a link still in use is
  /// given up like a lost one, since a screen that has stopped updating must
  /// not pass for a live one. It is not redialled, as the fault would only
  /// repeat, and it is reported and not swallowed: it is a bug to be seen.
  void _faulted(Object fault, StackTrace stack, {required bool current}) {
    if (current) {
      _cancelConnection();
      _set(() {
        error = 'Scribe ran into a problem and closed the connection.';
        status = 'Disconnected';
      });
    }
    FlutterError.reportError(
      FlutterErrorDetails(
        exception: fault,
        stack: stack,
        library: 'scribe connection',
        context: ErrorDescription('while reading from a computer'),
      ),
    );
  }

  /// Keep what the open session's project shows current while the session
  /// is open. A computer too old to say is never asked.
  ///
  /// Asking what the project shows costs the computer a read of its memory,
  /// and it sends nothing back while the revision named is still the one it
  /// has. Asking for the board's issues is different: see [_boardDue].
  void _watchProject(RemoteSession remote, {bool soon = false}) {
    _projectTimer?.cancel();
    final workspace = selected?.workspaceId;
    if (workspace == null || !remote.projectAvailable()) return;
    // The computer can move an open session to another workspace, whose
    // project is then the one to show.
    if (_projectWorkspace != workspace) _set(() => _forgetProject(workspace));
    _projectTimer = Timer(
      soon ? Duration.zero : const Duration(seconds: 5),
      () async {
        // What comes back is the workspace's, whichever of its sessions is
        // open by then, or none.
        bool current() =>
            identical(remote, _remote) && _projectWorkspace == workspace;
        if (!current() || selected == null || !_foreground) return;
        try {
          final next = await remote.project(
            workspaceId: workspace,
            known: project?.revision,
          );
          if (!current()) return;
          if (next != null) _set(() => project = next);
          if (_boardDue()) {
            final asked = DateTime.now();
            final board = await remote.board(
              workspaceId: workspace,
              known: _lanesRevision,
            );
            if (!current()) return;
            _boardAsked = asked;
            if (board != null) {
              _set(() {
                lanes = board.lanes;
                _lanesRevision = board.revision;
              });
            }
          }
        } on Failure catch (failure) {
          if (failure.code == FailureCode.accessDenied &&
              identical(remote, _remote)) {
            _disconnected(failure);
            return;
          }
          // A lost link is the screen poll's to report and retry, and a
          // refusal leaves what was last shown.
        } catch (fault, stack) {
          _faulted(fault, stack, current: current());
          return;
        }
        if (current() && selected != null) _watchProject(remote);
      },
    );
  }

  /// Whether to ask for the board's issues on this round. Asking tells the
  /// computer someone is looking at the board, which has it read the board
  /// again once its copy has aged, so it is done no more than looking
  /// warrants: when a session is opened, once a minute while its workspace
  /// has a board, and every round while the board is on screen. It is also
  /// done at once when the board described is not the one held.
  bool _boardDue() {
    final asked = _boardAsked;
    if (asked == null || _boardOpen) return true;
    final board = project?.board;
    if (board == null) return false;
    return board.revision != _lanesRevision ||
        DateTime.now().difference(asked) >= const Duration(minutes: 1);
  }

  /// Show the open session's board, above the session.
  void openBoard() {
    if (selected == null || _boardOpen) return;
    _set(() => _boardOpen = true);
    final remote = _remote;
    if (remote != null) _watchProject(remote, soon: true);
  }

  /// Return from the board to the session it belongs to.
  void closeBoard() {
    if (_boardOpen) _set(() => _boardOpen = false);
  }

  static String controlStatus(ControlState control) {
    if (control.yours) return 'You control this session';
    if (control.shared) return 'Typing is shared with the computer';
    if (control.pending) return 'Waiting for approval on the computer';
    return 'Viewing';
  }

  Future<bool> _operate(
    Future<ControlState?> Function(RemoteSession remote) operation, {
    bool sendsInput = false,
  }) async {
    final remote = _remote;
    if (remote == null || busy || !_foreground || waitingForFrame) return false;
    if (sendsInput) {
      // A send waits behind existing strokes, but cannot follow them into
      // another view or start after another operation has taken its turn.
      final waiting = _generation;
      final input = _inputGeneration;
      await _drained;
      if (_disposed ||
          waiting != _generation ||
          input != _inputGeneration ||
          busy ||
          !canType) {
        return false;
      }
    }
    _timer?.cancel();
    // Ignore an older viewport completing after this control operation.
    final generation = ++_generation;
    _forceFrame = true;
    _polling = false;
    _set(() {
      busy = true;
      error = null;
    });
    if (_disposed || generation != _generation) return false;
    try {
      final next = await operation(remote);
      if (_disposed || generation != _generation) return false;
      if (next != null) {
        _set(() {
          control = next;
          status = controlStatus(next);
        });
      }
      return true;
    } on Failure catch (failure) {
      if (_disposed || generation != _generation) return false;
      _operationFailed(failure);
      return false;
    } finally {
      if (!_disposed && generation == _generation) {
        _set(() => busy = false);
        unawaited(_poll(generation));
      }
    }
  }

  /// Take control, or give it back, or withdraw a request still waiting.
  Future<void> toggleControl() => _operate(
    (remote) => control?.yours == true || control?.pending == true
        ? remote.releaseControl()
        : remote.takeControl(),
  );

  /// Resize only the controlled session. Releasing control restores the
  /// computer's own size.
  Future<void> resize(int columns, int rows) => _operate((remote) async {
    await remote.resize(columns: columns, rows: rows);
    return null;
  });

  /// Send composed text as one write, behind any strokes still queued. Text
  /// with line breaks travels as a paste so the program sees one block.
  Future<bool> sendText(String text, {required bool submit}) async {
    if (!_types(control) || (text.isEmpty && !submit)) return false;
    return _operate((remote) async {
      // Typed text is one line without tabs; anything else is a paste.
      if (text.contains(RegExp(r'[\t\n\r]'))) {
        final generation = _generation;
        await _sendInput(() => remote.sendPaste(text: text), composed: true);
        if (submit && generation == _generation) {
          await _sendInput(
            () => remote.sendKey(
              key: TerminalKey.enter,
              held: const Held(shift: false, alt: false, control: false),
            ),
            composed: true,
          );
        }
      } else {
        await _sendInput(
          () => remote.sendText(text: text, submit: submit),
          composed: true,
        );
      }
      return null;
    }, sendsInput: true);
  }

  Future<bool> sendPaste(String text) async {
    if (!_types(control)) return false;
    return _operate((remote) async {
      await _sendInput(() => remote.sendPaste(text: text), composed: true);
      return null;
    }, sendsInput: true);
  }

  /// [composed] text is reported unsent when its link closes under it, and is
  /// still there to send again.
  Future<void> _sendInput(
    Future<void> Function() send, {
    bool composed = false,
  }) async {
    final request = Object();
    _pendingInput[request] = selected!;
    bool? inputUncertain;
    try {
      await send();
      // Confirmed too late: a second copy would be a second delivery.
      inputUncertain = composed && _interruptedInput.containsKey(request);
    } on Failure catch (failure) {
      inputUncertain = failure.inputUncertain;
      rethrow;
    } finally {
      final pending = _pendingInput.remove(request);
      if (inputUncertain != null) {
        final interrupted = _interruptedInput.remove(request);
        final session = pending ?? interrupted;
        if (session != null && inputUncertain) {
          _set(() => _unconfirmedSessions[session.id] = session.title);
        } else if (interrupted != null && !_disposed) {
          notifyListeners();
        }
      }
    }
  }

  void report(String? message) => _set(() => error = message);

  void acknowledgeDelivery() => _set(() {
    _interruptedInput.clear();
    _unconfirmedSessions.clear();
  });

  void _operationFailed(Failure failure) {
    if (failure.code == FailureCode.accessDenied ||
        linkLost(code: failure.code)) {
      _disconnected(failure);
      return;
    }
    if (failure.code == FailureCode.inputUncertain) _cancelConnection();
    _set(() {
      error = failure.code == FailureCode.inputUncertain
          ? null
          : failure.message;
      if (_remote == null) status = 'Disconnected';
    });
  }

  /// Arm a modifier for the next stroke; a second tap locks it, a third
  /// clears it.
  void toggleModifier(int bit) => _set(() {
    if (_locked & bit != 0) {
      _locked &= ~bit;
      _mods &= ~bit;
    } else if (_mods & bit != 0) {
      _locked |= bit;
    } else {
      _mods |= bit;
    }
  });

  /// A named key from the key row or a menu, with any latched modifiers.
  /// A [repeat] from a held key is dropped while earlier strokes are still
  /// in flight, so it repeats only as fast as the link delivers.
  void press(TerminalKey key, {bool repeat = false}) {
    if (repeat && _strokes.isNotEmpty) return;
    enqueue((text: '', key: key, modifiers: _mods));
  }

  /// One character's key with [modifiers] held, as Control and c, with any
  /// latched modifiers.
  void chord(String character, int modifiers) =>
      enqueue((text: character, key: null, modifiers: modifiers | _mods));

  /// Text the on-screen keyboard committed. A latched modifier turns one
  /// character into a chord instead.
  void type(String text) {
    if (text.isEmpty) return;
    if (_mods != 0 && text.runes.length == 1) {
      chord(text, 0);
    } else {
      enqueue((text: text, key: null, modifiers: 0));
    }
  }

  /// Hardware key presses, lowered by `keys.dart`. Returns whether the key
  /// was taken for the session.
  bool hardwareKey(KeyEvent event) {
    final keyboard = HardwareKeyboard.instance;
    if (event is KeyUpEvent || busy || !canType || keyboard.isMetaPressed) {
      return false;
    }
    final down = keyboard.logicalKeysPressed;
    final held =
        _mods |
        (keyboard.isShiftPressed ? modShift : 0) |
        (down.contains(LogicalKeyboardKey.altLeft) ? modAlt : 0) |
        (keyboard.isControlPressed ? modControl : 0);
    final stroke = terminalStroke(
      event.logicalKey,
      event.character,
      held,
      // Android reports AltGr as the right Alt, and an iPhone keyboard's
      // right Option does the same job.
      altGr:
          down.contains(LogicalKeyboardKey.altRight) ||
          down.contains(LogicalKeyboardKey.altGraph),
    );
    if (stroke == null) return false;
    // A held key repeats only as fast as the link delivers it.
    if (event is! KeyRepeatEvent || _strokes.isEmpty) enqueue(stroke);
    return true;
  }

  void enqueue(Stroke stroke) {
    if (!canType) return;
    if (_mods != _locked) _set(() => _mods = _locked);
    // Typing always answers the live screen, never a page of history.
    if (_offset != 0) scrollTo(0);
    if (_strokes.length < 256) _strokes.add(stroke);
    if (!_draining) _drained = _drain();
  }

  /// Admit at most one notch per round trip. Never queue a long swipe behind
  /// typing or let it keep scrolling after the finger lifts.
  void wheel(int column, int row, bool up) {
    if (_draining || busy || !_foreground || !canType || frame?.wheel != true) {
      return;
    }
    _drained = _drain(wheel: (column: column, row: row, up: up));
  }

  Future<void> _drain({({int column, int row, bool up})? wheel}) async {
    final remote = _remote;
    final generation = _inputGeneration;
    bool current() => generation == _inputGeneration;
    _draining = true;
    try {
      if (remote == null) return;
      if (wheel != null) {
        await _sendInput(
          () => remote.sendWheel(
            column: wheel.column,
            row: wheel.row,
            up: wheel.up,
          ),
        );
        if (current()) _pollNow();
      }
      while (current() && _strokes.isNotEmpty && _types(control)) {
        final first = _strokes.removeAt(0);
        var text = first.text;
        // Consecutive typed characters travel as one write.
        while (first.literal && _strokes.isNotEmpty && _strokes.first.literal) {
          text += _strokes.removeAt(0).text;
        }
        final key = first.key;
        await _sendInput(() {
          if (first.literal) return remote.sendText(text: text, submit: false);
          if (key != null) return remote.sendKey(key: key, held: first.held);
          return remote.sendChord(character: text, held: first.held);
        });
        // Read the echo now instead of waiting out the poll timer.
        if (current()) _pollNow();
      }
    } on Failure catch (failure) {
      // Later strokes are never sent after one whose delivery failed.
      if (current()) _operationFailed(failure);
    } finally {
      if (current()) {
        _strokes.clear();
        _draining = false;
      }
    }
  }

  void _pollNow() {
    // With no link there is nothing to read, and nothing of this to cancel.
    if (_remote == null || waitingForFrame) return;
    _timer?.cancel();
    unawaited(_poll(_generation));
  }

  /// Show output [rows] back from live. Local only: nothing is sent to the
  /// session.
  void scrollTo(int rows) {
    final next = rows.clamp(0, frame?.availableHistory ?? 0);
    if (next == _offset) return;
    _offset = next;
    notifyListeners();
    _pollNow();
  }

  static const _maxRetries = 5;
  static Duration _backoff(int attempt) =>
      Duration(milliseconds: 500 * (1 << attempt));

  void _retry(FailureCode code) {
    if (!_foreground ||
        host == null ||
        _retries >= _maxRetries ||
        !linkLost(code: code)) {
      return;
    }
    final delay = _backoff(_retries++);
    _set(() => _retrying = true);
    _retryTimer = Timer(delay, () {
      _retrying = false;
      if (!_disposed && _foreground && host != null) {
        unawaited(connect(host!, resume: true));
      }
    });
  }

  /// Redial after a drop, reopening the session that was on screen.
  Future<void> reconnect() async {
    final target = host;
    if (target == null) return;
    _retries = 0;
    await connect(target, resume: true);
  }

  /// Leave the open session and return to the list. The session itself keeps
  /// running on the computer.
  Future<void> backToSessions() => _leaveSession();

  /// What the user reads when the session they had open is gone.
  static const _sessionEnded = 'That session has ended. Choose another one.';

  /// Return to the list, with a [notice] when the computer ended the
  /// session, refused its screen or could not provide one within the retry
  /// budget.
  Future<void> _leaveSession({String? notice}) async {
    final remote = _remote;
    final target = host;
    // After a failed read, detaching releases any control still held.
    final held =
        notice == null && (control?.yours == true || control?.pending == true);
    _frameRetries = 0;
    _timer?.cancel();
    // A dial that has its link but has not yet said so is given up with the
    // view it was for, and made again for the list: its own end would find
    // the view gone, and leave the link busy and unwatched.
    final dialling = _dial != null;
    final generation = ++_generation;
    _polling = false;
    // The server accepts only one attachment per link. Keep the list from
    // opening another session until this one has detached.
    busy = remote != null && !dialling;
    _resetInput();
    forgetLayouts();
    // What the workspace's project showed is kept for its next session.
    _projectTimer?.cancel();
    _set(() {
      selected = null;
      control = null;
      _dropFrame();
      _boardOpen = false;
      _offset = 0;
      if (!_accessDenied) error = notice;
      status = remote == null ? 'Disconnected' : 'Connected';
    });
    if (remote == null || dialling) {
      if (target != null && !_accessDenied) await connect(target);
      return;
    }
    bool current() =>
        !_disposed && generation == _generation && selected == null;
    try {
      if (!current()) return;
      if (held) await remote.releaseControl();
      if (!current()) return;
      await remote.detach();
      if (!current()) return;
      _set(() => busy = false);
      final rows = await remote.sessions();
      if (current()) _set(() => sessions = rows);
    } on Failure catch (failure) {
      if (!current()) return;
      if (failure.code == FailureCode.accessDenied) {
        _disconnected(failure);
        return;
      }
      // A link that cannot detach cleanly is replaced, never reused.
      if (target != null) {
        final connecting = connect(target);
        final replacement = _generation;
        await connecting;
        if (notice != null &&
            replacement == _generation &&
            !_disposed &&
            online &&
            selected == null &&
            error == null) {
          _set(() => error = notice);
        }
      }
    } catch (fault, stack) {
      _faulted(fault, stack, current: current());
    }
  }

  void leaveHost() {
    _cancelConnection();
    forgetLayouts();
    _set(() {
      host = null;
      selected = null;
      _dropFrame();
      _forgetProject();
      sessions = [];
      windows = [];
      shownWorkspaces.clear();
      shownTabs.clear();
      previews.clear();
      error = null;
      status = 'Choose a computer';
    });
  }

  /// How long a search of the local network listens for computers.
  static const discoveryWindow = Duration(seconds: 3);

  /// The most computers one search lists.
  static const maxFound = 32;

  /// An explicit search of the local network. The advert only supplies an
  /// address; connecting still verifies the host's real fingerprint.
  Future<void> discover() async {
    if (searching) return;
    _set(() => searching = true);
    try {
      final adverts = await device.discoverHosts(
        scribeService,
        discoveryWindow.inMilliseconds,
        maxFound,
      );
      _set(() {
        found = [
          for (final advert in adverts.take(maxFound))
            // Adverts are untrusted: keep only well-formed endpoints.
            if (advert.address.isNotEmpty &&
                advert.address.length <= 253 &&
                advert.port > 0 &&
                advert.port < 65536)
              (
                name: advert.name,
                host: SavedHost(
                  address: advert.address,
                  port: advert.port,
                  tailnet: false,
                  name: SavedHost.cleanName(advert.name),
                ),
              ),
        ];
      });
    } on PlatformException catch (failure) {
      _set(() => error = deviceProblem(failure));
    } finally {
      _set(() => searching = false);
    }
  }

  /// Connect to an address, reusing a saved host's pin when one matches.
  Future<void> connectTo(SavedHost candidate) {
    final known = saved.hosts.where((item) => item.key == candidate.key);
    return connect(known.isEmpty ? candidate : known.first);
  }

  /// The endpoint a typed address and port name, or null when they do not
  /// name one.
  static SavedHost? parseHost(String address, String portText, bool tailnet) {
    final port = int.tryParse(portText.trim());
    final name = address.trim();
    if (name.isEmpty || port == null || port < 1 || port > 65535) return null;
    return SavedHost(address: name, port: port, tailnet: tailnet);
  }

  Future<void> forget(SavedHost target) => _store(() => saved.forget(target));

  Future<void> rename(SavedHost target, String name) =>
      _store(() => saved.remember(target.withName(SavedHost.cleanName(name))));

  Future<void> _store(Future<void> Function() change) async {
    try {
      await change();
      _set(() {});
    } on PlatformException catch (failure) {
      _set(() => error = deviceProblem(failure));
    } on FormatException catch (failure) {
      _set(() => error = failure.message);
    }
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _cancelConnection();
    _disposed = true;
    images?.dispose();
    images = null;
    frameView.dispose();
    previewsChanged.dispose();
    super.dispose();
  }
}
