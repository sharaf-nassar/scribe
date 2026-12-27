import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/connection.dart';
import 'package:scribe_mobile/keys.dart';
import 'package:scribe_mobile/src/rust/api/simple.dart';
import 'package:scribe_mobile/src/rust/frb_generated.dart';
import 'package:scribe_mobile/terminal_view.dart';

import 'support.dart';

const _lost = Failure(
  code: FailureCode.connection,
  message: 'The connection to that computer was lost.',
);

/// What the computer answers about a session that is gone, on a link that
/// is not.
const _ended = Failure(
  code: FailureCode.sessionEnded,
  message: 'That session has ended.',
);

/// What the app makes of a computer that removed this device.
const _denied = Failure(
  code: FailureCode.accessDenied,
  message: 'This device\'s access to that computer was removed.',
);

/// What the computer answers when it could not capture the screen in time.
const _notReady = Failure(
  code: FailureCode.notReady,
  message: 'That session is not ready yet. Try again in a moment.',
);

const _tick = Duration(milliseconds: 50);

DisplayFrame _screen(
  String line, {
  ControlState control = viewing,
  int history = 0,
}) => frameOf([line], columns: 24, rows: 4, control: control, history: history);

/// A link to [host] with its first session open and its screen showing.
Future<Connection> _opened(FakeHost host) async {
  final link = Connection(dial: host.dial);
  await link.connect(demoHost);
  await link.open(link.sessions.first);
  expect(link.online, isTrue);
  expect(link.frame, isNotNull);
  return link;
}

// The real connection against a computer that fails on demand. The dial is
// the only thing replaced: which failures mean the link is gone is still the
// Rust side's answer. Time is the test's, so a backoff takes no time to wait
// out; each test ends by disposing the link, which stops its timers.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async => RustLib.init());

  testWidgets('a dropped link is redialled five times, each wait twice the '
      'last, and then left to the user', (tester) async {
    final remote = FakeRemote(rows: sampleSessions, screen: _screen('ready'));
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    remote.failing['frame'] = _lost;
    await tester.pump(_tick);
    expect(link.online, isFalse);
    expect(link.status, 'Disconnected');
    expect(link.error, _lost.message);
    // The session and its last screen stay, for the redial to come back to.
    expect(link.selected, isNotNull);
    expect(link.frame, isNotNull);

    for (final (attempt, wait) in const [500, 1000, 2000, 4000, 8000].indexed) {
      expect(link.retrying, isTrue);
      await tester.pump(Duration(milliseconds: wait - 1));
      expect(host.dials, attempt + 1, reason: 'dialled before ${wait}ms');
      await tester.pump(const Duration(milliseconds: 1));
      expect(host.dials, attempt + 2, reason: 'not dialled at ${wait}ms');
    }
    expect(link.retrying, isFalse);
    await tester.pump(const Duration(minutes: 1));
    expect(host.dials, 6);
    expect(link.status, 'Disconnected');
    link.dispose();
  });

  // @lat: [[test#Test Harness#Mobile Session Observer]]
  testWidgets('a shutdown answered to input redials observation without '
      'replaying input', (tester) async {
    final first = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final second = FakeRemote(rows: sampleSessions, screen: _screen('back'));
    final host = FakeHost()..answers.addAll([first, second]);
    final link = await _opened(host);

    final reply = first.held = Completer<void>();
    final sending = link.sendText('once', submit: true);
    await tester.pump();
    expect(first.asked.last, 'sendText');
    reply.completeError(
      const Failure(
        code: FailureCode.closed,
        message: 'That computer ended the connection.',
        inputUncertain: true,
      ),
    );
    expect(await sending, isFalse);
    expect(link.deliveryWarning, contains(sampleSessions.first.title));
    expect(link.retrying, isTrue);
    await tester.pump(const Duration(milliseconds: 499));
    expect(host.dials, 1);
    await tester.pump(const Duration(milliseconds: 1));
    expect(host.dials, 2);
    expect(link.selected, sampleSessions.first);
    expect(transcriptOf(link.frame!), contains('back'));
    expect(link.canType, isFalse);
    expect(second.asked, isNot(contains('sendText')));
    expect(link.deliveryWarning, contains(sampleSessions.first.title));
    link.dispose();
  });

  testWidgets('a redial that connects reopens the session that was on screen '
      'and starts the count again', (tester) async {
    final first = FakeRemote(rows: sampleSessions, screen: _screen('before'));
    final second = FakeRemote(rows: sampleSessions, screen: _screen('after'));
    final host = FakeHost()..answers.addAll([first, second]);
    final link = await _opened(host);
    final open = link.selected!;

    first.failing['frame'] = _lost;
    await tester.pump(_tick);
    expect(link.retrying, isTrue);
    await tester.pump(const Duration(milliseconds: 500));
    expect(link.online, isTrue);
    expect(link.retrying, isFalse);
    expect(link.error, isNull);
    expect(link.selected!.id, open.id);
    expect(second.asked, contains('attach'));
    expect(transcriptOf(link.frame!), contains('after'));

    // Had the count carried over, this wait would be a second long.
    second.failing['frame'] = _lost;
    await tester.pump(_tick);
    expect(link.online, isFalse);
    await tester.pump(const Duration(milliseconds: 550));
    expect(host.dials, 3);
    link.dispose();
  });

  testWidgets('scrolling the last screen while a redial waits does not call '
      'the redial off', (tester) async {
    final first = FakeRemote(
      rows: sampleSessions,
      screen: _screen('before', history: 40),
    );
    final second = FakeRemote(rows: sampleSessions, screen: _screen('after'));
    final host = FakeHost()..answers.addAll([first, second]);
    final link = await _opened(host);

    first.failing['frame'] = _lost;
    await tester.pump(_tick);
    expect(link.retrying, isTrue);
    // The screen left up is the last one received, and it still scrolls.
    link.scrollTo(3);
    expect(link.offset, 3);
    await tester.pump(const Duration(milliseconds: 500));
    expect(host.dials, 2);
    expect(link.retrying, isFalse);
    expect(link.online, isTrue);
    link.dispose();
  });

  testWidgets('a waiting redial is called off by leaving, by the background '
      'and by the user redialling', (tester) async {
    Future<(Connection, FakeHost)> waiting() async {
      final remote = FakeRemote(rows: sampleSessions, screen: _screen('ready'));
      final host = FakeHost()..answers.add(remote);
      final link = await _opened(host);
      remote.failing['frame'] = _lost;
      await tester.pump(_tick);
      expect(link.retrying, isTrue);
      return (link, host);
    }

    final (left, leftHost) = await waiting();
    left.leaveHost();
    expect(left.retrying, isFalse);
    await tester.pump(const Duration(minutes: 1));
    expect(leftHost.dials, 1);
    left.dispose();

    final (hidden, hiddenHost) = await waiting();
    hidden.didChangeAppLifecycleState(AppLifecycleState.paused);
    expect(hidden.retrying, isFalse);
    await tester.pump(const Duration(minutes: 1));
    expect(hiddenHost.dials, 1);
    hidden.dispose();

    // The user's own redial is the only one made, and its failure is theirs
    // to see: it starts the count again and waits half a second.
    final (redialled, redialledHost) = await waiting();
    await redialled.reconnect();
    expect(redialledHost.dials, 2);
    expect(redialled.retrying, isTrue);
    await tester.pump(const Duration(milliseconds: 499));
    expect(redialledHost.dials, 2);
    await tester.pump(const Duration(milliseconds: 1));
    expect(redialledHost.dials, 3);
    redialled.dispose();
  });

  testWidgets('a session that ended while the link was away is reported and '
      'not reopened', (tester) async {
    final first = FakeRemote(rows: sampleSessions, screen: _screen('ready'));
    final second = FakeRemote(rows: sampleSessions.sublist(1));
    final host = FakeHost()..answers.addAll([first, second]);
    final link = await _opened(host);

    first.failing['frame'] = _lost;
    await tester.pump(_tick);
    await tester.pump(const Duration(milliseconds: 500));
    expect(link.online, isTrue);
    expect(link.selected, isNull);
    expect(link.frame, isNull);
    expect(link.error, 'That session has ended. Choose another one.');
    expect(second.asked, isNot(contains('attach')));
    link.dispose();
  });

  testWidgets('a session that ends on the computer returns to its list on the '
      'same link', (tester) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);
    final ended = link.selected!;
    expect(link.controlling, isTrue);

    remote.rows = sampleSessions.sublist(1);
    remote.failing['frame'] = _ended;
    await tester.pump(_tick);
    expect(link.online, isTrue);
    expect(link.status, 'Connected');
    expect(link.selected, isNull);
    expect(link.frame, isNull);
    expect(link.control, isNull);
    expect(link.error, 'That session has ended. Choose another one.');
    expect(
      link.sessions.map((session) => session.id),
      isNot(contains(ended.id)),
    );
    // Nothing was redialled, and only the view was given up: the control
    // went with the session, and asking to release it would be refused.
    expect(link.retrying, isFalse);
    expect(host.dials, 1);
    expect(remote.asked, contains('detach'));
    expect(remote.asked, isNot(contains('releaseControl')));
    expect(remote.asked, isNot(contains('close')));

    // The link is still good for the sessions that remain.
    remote
      ..failing.clear()
      ..screen = _screen('another');
    await link.open(link.sessions.first);
    expect(link.error, isNull);
    expect(transcriptOf(link.frame!), contains('another'));
    expect(host.dials, 1);
    link.dispose();
  });

  testWidgets('opening a session that has just ended leaves the link up', (
    tester,
  ) async {
    final remote = FakeRemote(rows: sampleSessions);
    final host = FakeHost()..answers.add(remote);
    final link = Connection(dial: host.dial);
    await link.connect(demoHost);

    remote.failing['attach'] = _ended;
    await link.open(link.sessions.first);
    expect(link.online, isTrue);
    expect(link.busy, isFalse);
    expect(link.selected, isNull);
    expect(link.error, 'That session has ended. Choose another one.');
    expect(host.dials, 1);
    link.dispose();
  });

  testWidgets('a session reported ended over a link that is itself gone gets '
      'a new link, not a dead one', (tester) async {
    final first = FakeRemote(rows: sampleSessions, screen: _screen('ready'));
    final second = FakeRemote(rows: sampleSessions.sublist(1));
    final host = FakeHost()..answers.addAll([first, second]);
    final link = await _opened(host);

    // A computer that ends the connection says why in place of its answer,
    // and every request after that finds the link closed.
    first.failing['frame'] = _ended;
    first.failing['detach'] = const Failure(
      code: FailureCode.closed,
      message: 'The connection to that computer is closed.',
    );
    await tester.pump(_tick);
    expect(first.asked, contains('close'));
    expect(host.dials, 2);
    expect(link.online, isTrue);
    expect(link.selected, isNull);
    expect(link.sessions, hasLength(sampleSessions.length - 1));
    expect(link.error, 'That session has ended. Choose another one.');
    link.dispose();
  });

  testWidgets('a link that drops with no session open is redialled too', (
    tester,
  ) async {
    final first = FakeRemote(rows: sampleSessions);
    final second = FakeRemote(rows: sampleSessions.sublist(1));
    final host = FakeHost()..answers.addAll([first, second]);
    final link = Connection(dial: host.dial);
    await link.connect(demoHost);
    expect(link.sessions, hasLength(sampleSessions.length));

    // The list is read again at once and then every two seconds.
    await tester.pump(const Duration(milliseconds: 1));
    expect(first.asked.where((request) => request == 'sessions'), hasLength(2));
    first.failing['sessions'] = _lost;
    await tester.pump(const Duration(seconds: 2));
    expect(link.online, isFalse);
    expect(link.retrying, isTrue);
    await tester.pump(const Duration(milliseconds: 500));
    expect(link.online, isTrue);
    expect(link.sessions, hasLength(sampleSessions.length - 1));
    link.dispose();
  });

  testWidgets('only a lost link is redialled', (tester) async {
    // A first dial that fails is the user's to try again.
    final nowhere = FakeHost();
    final unreached = Connection(dial: nowhere.dial);
    await unreached.connect(demoHost);
    expect(unreached.online, isFalse);
    expect(unreached.status, 'Disconnected');
    expect(unreached.error, isNotNull);
    expect(unreached.retrying, isFalse);
    await tester.pump(const Duration(minutes: 1));
    expect(nowhere.dials, 1);
    unreached.dispose();

    // So is a link the computer ended on purpose.
    final remote = FakeRemote(rows: sampleSessions, screen: _screen('ready'));
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);
    remote.failing['frame'] = _denied;
    await tester.pump(_tick);
    expect(link.online, isFalse);
    expect(link.error, _denied.message);
    expect(link.retrying, isFalse);
    await tester.pump(const Duration(minutes: 1));
    expect(host.dials, 1);
    link.dispose();
  });

  testWidgets('a fault in the app itself ends the link in sight of the user '
      'and is reported, wherever it is met', (tester) async {
    // What a bridge whose generated half is out of date throws: no failure
    // the computer sent, and nothing the loops that read from it expect.
    final fault = StateError('unimplemented');
    for (final request in ['frame', 'sessions', 'project']) {
      final remote = FakeRemote(rows: sampleSessions, screen: _screen('ready'))
        ..describesProjects = true;
      final host = FakeHost()..answers.add(remote);
      final link = await _opened(host);
      await tester.pump(const Duration(milliseconds: 1));
      expect(tester.takeException(), isNull);

      remote.failing[request] = fault;
      await tester.pump(const Duration(seconds: 5));
      expect(tester.takeException(), same(fault), reason: request);
      expect(link.online, isFalse, reason: request);
      expect(link.status, 'Disconnected', reason: request);
      expect(link.error, contains('ran into a problem'), reason: request);
      // The same fault would only be met again.
      expect(link.retrying, isFalse, reason: request);
      await tester.pump(const Duration(minutes: 1));
      expect(host.dials, 1, reason: request);
      link.dispose();
    }
  });

  testWidgets('a fault met while opening a session ends the link in sight '
      'too, and does not leave it busy', (tester) async {
    final fault = StateError('unimplemented');
    final remote = FakeRemote(rows: sampleSessions, screen: _screen('ready'));
    final host = FakeHost()..answers.add(remote);
    final link = Connection(dial: host.dial);
    await link.connect(demoHost);

    remote.failing['attach'] = fault;
    await link.open(link.sessions.first);
    expect(tester.takeException(), same(fault));
    expect(link.busy, isFalse);
    expect(link.online, isFalse);
    expect(link.status, 'Disconnected');
    expect(link.error, contains('ran into a problem'));
    expect(link.retrying, isFalse);
    link.dispose();
  });

  testWidgets('leaving a session while it is still being opened, or while '
      'text is still crossing the link, leaves the link free', (tester) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = Connection(dial: host.dial);
    await link.connect(demoHost);

    // The computer has not answered the open when the user goes back.
    remote.unanswered['attach'] = Completer<void>();
    final opening = link.open(link.sessions.first);
    await tester.pump();
    expect(link.busy, isTrue);
    await link.backToSessions();
    expect(link.busy, isFalse);
    remote.unanswered.remove('attach')!.complete();
    await opening;
    expect(link.busy, isFalse);
    expect(link.selected, isNull);

    // The link opens a session again, and is left with text still crossing.
    await link.open(link.sessions.first);
    expect(link.frame, isNotNull);
    expect(link.controlling, isTrue);
    final crossing = Completer<void>();
    remote.held = crossing;
    final sending = link.sendText('make deploy', submit: true);
    await tester.pump();
    expect(remote.asked.last, 'sendText');
    expect(link.busy, isTrue);
    await link.backToSessions();
    expect(link.busy, isFalse);
    expect(link.deliveryWarning, isNull);
    remote.held = null;
    crossing.complete();
    expect(await sending, isFalse);
    expect(link.busy, isFalse);
    expect(link.online, isTrue);
    expect(host.dials, 1);
    expect(remote.sent, ['make deploy\n']);
    expect(link.deliveryWarning, isNull);

    // Leaving the computer later still has nothing undelivered to warn of.
    await link.open(link.sessions.first);
    expect(link.frame, isNotNull);
    link.leaveHost();
    expect(link.deliveryWarning, isNull);
    link.dispose();
  });

  testWidgets('a late unconfirmed send names the session it left without '
      'changing the newer session', (tester) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    final oldReply = remote.held = Completer<void>();
    final oldSend = link.sendText('first', submit: true);
    await tester.pump();
    expect(remote.asked.last, 'sendText');
    final release = remote.unanswered['releaseControl'] = Completer<void>();
    final leaving = link.backToSessions();
    expect(remote.asked.last, 'releaseControl');
    expect(link.deliveryWarning, isNull);

    expect(link.busy, isTrue);
    await link.open(sampleSessions[1]);
    expect(link.selected, isNull);
    release.complete();
    await leaving;
    expect(remote.asked, contains('detach'));
    expect(link.busy, isFalse);
    await link.open(sampleSessions[1]);
    final newReply = remote.held = Completer<void>();
    final newSend = link.sendPaste('second');
    await tester.pump();
    expect(remote.asked.last, 'sendPaste');
    expect(link.busy, isTrue);

    oldReply.completeError(
      const Failure(
        code: FailureCode.inputUncertain,
        message: 'Delivery is uncertain.',
        inputUncertain: true,
      ),
    );
    expect(await oldSend, isFalse);
    expect(link.deliveryWarning, contains(sampleSessions.first.title));
    expect(link.selected, sampleSessions[1]);
    expect(link.busy, isTrue);
    expect(link.controlling, isTrue);
    expect(link.error, isNull);
    newReply.complete();
    expect(await newSend, isTrue);
    expect(remote.sent, ['second']);
    expect(host.dials, 1);
    expect(link.deliveryWarning, contains(sampleSessions.first.title));
    link.dispose();
  });

  testWidgets('closing a link with unfinished sends warns for each session '
      'and late results cannot repeat a checked warning', (tester) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    final oldReply = remote.held = Completer<void>();
    final oldSend = link.sendText('first', submit: true);
    await tester.pump();
    await link.backToSessions();
    await link.open(sampleSessions[1]);
    final newReply = remote.held = Completer<void>();
    final newSend = link.sendPaste('second');
    await tester.pump();
    link.leaveHost();
    for (final session in sampleSessions.take(2)) {
      expect(link.deliveryWarning, contains(session.title));
    }
    link.acknowledgeDelivery();

    oldReply.completeError(
      const Failure(
        code: FailureCode.connection,
        message: 'The connection to that computer was lost.',
        inputUncertain: true,
      ),
    );
    newReply.complete();
    expect(await oldSend, isFalse);
    expect(await newSend, isFalse);
    expect(link.deliveryWarning, isNull);
    link.dispose();
  });

  // @lat: [[test#Test Harness#Mobile Session Observer]]
  testWidgets('unconfirmed input names both sessions with the same title', (
    tester,
  ) async {
    const rows = [
      SessionRow(id: 'one', workspaceId: 'a', title: 'zsh'),
      SessionRow(id: 'two', workspaceId: 'b', title: 'zsh'),
    ];
    final remote = FakeRemote(
      rows: rows,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    final firstReply = remote.held = Completer<void>();
    final first = link.sendText('first', submit: true);
    await tester.pump();
    await link.backToSessions();
    await link.open(rows.last);
    final secondReply = remote.held = Completer<void>();
    final second = link.sendText('second', submit: true);
    await tester.pump();
    const uncertain = Failure(
      code: FailureCode.inputUncertain,
      message: 'Delivery is uncertain.',
      inputUncertain: true,
    );
    firstReply.completeError(uncertain);
    expect(await first, isFalse);
    expect(link.deliveryWarning, contains('Check that session'));
    secondReply.completeError(uncertain);
    expect(await second, isFalse);
    expect(link.deliveryWarning, contains('Input to zsh, zsh'));
    expect(link.deliveryWarning, contains('Check those sessions'));
    link.dispose();
  });

  testWidgets('leaving after a composed paste starts skips the pending '
      'Enter even when the paste is confirmed', (tester) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    final reply = remote.held = Completer<void>();
    final sending = link.sendText('line one\nline two', submit: true);
    await tester.pump();
    expect(remote.asked.last, 'sendPaste');
    await link.backToSessions();
    await link.open(sampleSessions[1]);
    reply.complete();
    expect(await sending, isFalse);
    expect(remote.sent, ['line one\nline two']);
    expect(remote.asked, isNot(contains('sendKey')));
    expect(link.deliveryWarning, isNull);
    link.dispose();
  });

  testWidgets('a drain left in another session cannot send or clear newer '
      'strokes or start a waiting explicit send', (tester) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    final oldReply = remote.held = Completer<void>();
    link.type('old stroke');
    link.type('discard this stroke');
    final waiting = link.sendText('discard this send', submit: true);
    await link.backToSessions();
    await link.open(sampleSessions[1]);

    final newReply = remote.held = Completer<void>();
    link.type('new stroke');
    link.type('new queued stroke');
    expect(remote.asked.last, 'sendText');
    oldReply.complete();
    expect(await waiting, isFalse);
    expect(remote.sent, ['old stroke']);
    remote.held = null;
    newReply.complete();
    await tester.pump();
    expect(remote.sent, ['old stroke', 'new stroke', 'new queued stroke']);
    expect(link.deliveryWarning, isNull);
    link.dispose();
  });

  testWidgets('explicit sends waiting on the same strokes send only once', (
    tester,
  ) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    final reply = remote.held = Completer<void>();
    link.type('stroke');
    final sending = link.sendText('first', submit: true);
    final duplicate = link.sendText('first', submit: true);
    reply.complete();
    expect(await sending, isTrue);
    expect(await duplicate, isFalse);
    expect(remote.sent, ['stroke', 'first\n']);
    link.dispose();
  });

  testWidgets('leaving while a redial has its link but not yet its list '
      'dials again for the list, and that link is the one watched', (
    tester,
  ) async {
    final first = FakeRemote(rows: sampleSessions, screen: _screen('before'));
    final second = FakeRemote(rows: sampleSessions, screen: _screen('after'))
      ..unanswered['sessions'] = Completer<void>();
    final third = FakeRemote(rows: sampleSessions);
    final host = FakeHost()..answers.addAll([first, second, third]);
    final link = await _opened(host);

    first.failing['frame'] = _lost;
    await tester.pump(_tick);
    expect(link.retrying, isTrue);
    await tester.pump(const Duration(milliseconds: 500));
    expect(host.dials, 2);
    expect(second.asked, contains('sessions'));
    expect(link.busy, isTrue);

    final leaving = link.backToSessions();
    await tester.pump();
    second.unanswered.remove('sessions')!.complete();
    await leaving;
    await tester.pump();
    expect(host.dials, 3);
    expect(link.online, isTrue);
    expect(link.busy, isFalse);
    expect(link.selected, isNull);
    expect(link.status, 'Connected');

    // The list is read from the link in use from here on.
    third.rows = [sampleSessions.first];
    await tester.pump(const Duration(seconds: 2));
    expect(link.sessions, third.rows);
    link.dispose();
  });

  testWidgets('a refusal that leaves the link up is shown and the link kept', (
    tester,
  ) async {
    final remote = FakeRemote(rows: sampleSessions, screen: _screen('ready'));
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    remote.failing['takeControl'] = const Failure(
      code: FailureCode.refused,
      message: 'This host requires desktop approval.',
    );
    await link.toggleControl();
    expect(link.online, isTrue);
    expect(link.busy, isFalse);
    expect(link.error, 'This host requires desktop approval.');
    expect(link.deliveryWarning, isNull);
    link.dispose();
  });

  testWidgets('control that ends drops what was typed and not yet sent', (
    tester,
  ) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);
    expect(link.controlling, isTrue);

    // One stroke is crossing the link and one waits behind it, with Ctrl
    // locked for whatever comes next.
    remote.held = Completer<void>();
    link.type('a');
    link.type('b');
    link
      ..toggleModifier(modControl)
      ..toggleModifier(modControl);
    expect(link.lockedMods, modControl);

    remote.screen = _screen('ready');
    await tester.pump(_tick);
    expect(link.controlling, isFalse);
    expect(link.error, 'Control ended. Take control again when you are ready.');
    expect(link.mods, 0);
    expect(link.lockedMods, 0);

    remote.held!.complete();
    await tester.pump(_tick);
    expect(remote.sent, ['a']);
    expect(link.online, isTrue);
    link.dispose();
  });

  testWidgets('input still crossing when the link is cut leaves a warning '
      'that outlasts the reconnect, and is never sent again', (tester) async {
    final first = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final second = FakeRemote(rows: sampleSessions, screen: _screen('back'));
    final host = FakeHost()..answers.addAll([first, second]);
    final link = await _opened(host);

    first.held = Completer<void>();
    final sending = link.sendText('make deploy', submit: true);
    await tester.pump();
    expect(first.asked.last, 'sendText');
    link.didChangeAppLifecycleState(AppLifecycleState.paused);
    expect(link.online, isFalse);
    expect(link.status, 'Disconnected while in the background');
    expect(link.deliveryWarning, contains(sampleSessions.first.title));
    first.held!.completeError(
      const Failure(
        code: FailureCode.closed,
        message: 'The connection to that computer is closed.',
        inputUncertain: true,
      ),
    );
    expect(await sending, isFalse);

    // Nothing is dialled from the background, however long it lasts.
    await tester.pump(const Duration(minutes: 1));
    expect(host.dials, 1);
    link.didChangeAppLifecycleState(AppLifecycleState.resumed);
    await tester.pump(_tick);
    expect(link.online, isTrue);
    expect(host.dials, 2);
    expect(transcriptOf(link.frame!), contains('back'));
    expect(link.deliveryWarning, isNotNull);
    expect(second.sent, isEmpty);
    link.acknowledgeDelivery();
    expect(link.deliveryWarning, isNull);
    link.dispose();
  });

  // @lat: [[test#Test Harness#Mobile Session Observer]]
  testWidgets('composed text confirmed after its link closed still warns, '
      'and a typed key does not', (tester) async {
    for (final composed in [true, false]) {
      final remote = FakeRemote(
        rows: sampleSessions,
        screen: _screen('ready', control: controllingState),
      );
      final host = FakeHost()..answers.add(remote);
      final link = await _opened(host);

      remote.held = Completer<void>();
      Future<bool>? sending;
      if (composed) {
        sending = link.sendText('make deploy', submit: true);
      } else {
        link.type('x');
      }
      await tester.pump();
      link.didChangeAppLifecycleState(AppLifecycleState.paused);
      expect(link.deliveryWarning, contains(sampleSessions.first.title));
      remote.held!.complete();
      await tester.pump();
      // The sheet is told it was not sent and keeps the text.
      if (composed) expect(await sending, isFalse);
      expect(remote.sent, hasLength(1));
      expect(link.deliveryWarning, composed ? isNotNull : isNull);
      link.acknowledgeDelivery();
      expect(link.deliveryWarning, isNull);
      link.dispose();
    }
  });

  testWidgets('access the computer ended is dialled again only by the user, '
      'wherever the app learns of it', (tester) async {
    for (final request in ['frame', 'sessions', 'project', 'sendText']) {
      final remote = FakeRemote(
        rows: sampleSessions,
        screen: _screen('ready', control: controllingState),
      )..describesProjects = true;
      final back = FakeRemote(rows: sampleSessions, screen: _screen('back'));
      final host = FakeHost()..answers.addAll([remote, back]);
      final link = await _opened(host);
      await tester.pump(const Duration(milliseconds: 1));

      remote.failing[request] = request == 'sendText'
          ? Failure(
              code: _denied.code,
              message: _denied.message,
              inputUncertain: true,
            )
          : _denied;
      if (request == 'sendText') {
        expect(await link.sendText('make deploy', submit: true), isFalse);
        expect(link.deliveryWarning, contains(sampleSessions.first.title));
      }
      await tester.pump(const Duration(seconds: 5));
      expect(link.online, isFalse, reason: request);
      expect(link.error, _denied.message, reason: request);
      expect(link.retrying, isFalse, reason: request);

      // Neither coming back to the app nor leaving the session may ask the
      // computer to approve this device again.
      link
        ..didChangeAppLifecycleState(AppLifecycleState.paused)
        ..didChangeAppLifecycleState(AppLifecycleState.resumed);
      await link.backToSessions();
      await tester.pump(const Duration(minutes: 1));
      expect(host.dials, 1, reason: request);
      expect(link.error, _denied.message, reason: request);

      await link.reconnect();
      expect(host.dials, 2, reason: request);
      expect(link.online, isTrue, reason: request);
      link.dispose();
    }
  });

  // @lat: [[test#Test Harness#Mobile Session Observer]]
  testWidgets('revocation during a read clears the warning for input that '
      'was never sent', (tester) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    final frameReply = remote.unanswered['frame'] = Completer<void>();
    await tester.pump(_tick);
    expect(remote.asked.last, 'frame');
    final inputReply = remote.held = Completer<void>();
    link.type('queued');
    expect(remote.asked.last, 'sendText');
    frameReply.completeError(_denied);
    await tester.pump();
    expect(link.online, isFalse);
    expect(link.error, _denied.message);
    expect(link.deliveryWarning, contains(sampleSessions.first.title));
    inputReply.completeError(_denied);
    await tester.pump();
    expect(remote.sent, isEmpty);
    expect(link.deliveryWarning, isNull);
    await tester.pump(const Duration(seconds: 1));
    expect(host.dials, 1);
    link.dispose();
  });

  testWidgets('a redial the computer denies is the last one made for the user, '
      'and one it is only too busy for is not', (tester) async {
    for (final (code, dials) in [
      (FailureCode.accessDenied, 2),
      (FailureCode.authentication, 3),
    ]) {
      final first = FakeRemote(rows: sampleSessions, screen: _screen('ready'));
      final host = FakeHost()
        ..answers.addAll([
          first,
          Failure(code: code, message: 'Not now.'),
          FakeRemote(rows: sampleSessions, screen: _screen('back')),
        ]);
      final link = await _opened(host);
      first.failing['frame'] = _lost;
      await tester.pump(_tick);
      await tester.pump(const Duration(milliseconds: 500));
      expect(link.error, 'Not now.');
      await tester.pump(const Duration(minutes: 1));
      expect(host.dials, 2);

      link
        ..didChangeAppLifecycleState(AppLifecycleState.paused)
        ..didChangeAppLifecycleState(AppLifecycleState.resumed);
      await tester.pump(_tick);
      expect(host.dials, dials, reason: '$code');
      expect(link.online, code == FailureCode.authentication);
      link.dispose();
    }
  });

  testWidgets('a screen that was not ready keeps the link and turns typing '
      'off until the next read', (tester) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('before', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    remote.failing['frame'] = _notReady;
    await tester.pump(_tick);
    expect(link.online, isTrue);
    expect(link.waitingForFrame, isTrue);
    expect(link.canType, isFalse);
    expect(transcriptOf(link.frame!), contains('before'));
    link.type('lost');
    expect(await link.sendText('lost', submit: true), isFalse);
    await link.toggleControl();
    expect(remote.asked, isNot(contains('takeControl')));

    remote
      ..failing.clear()
      ..screen = _screen('after');
    await tester.pump(const Duration(milliseconds: 499));
    expect(link.waitingForFrame, isTrue);
    await tester.pump(const Duration(milliseconds: 1));
    expect(link.waitingForFrame, isFalse);
    expect(transcriptOf(link.frame!), contains('after'));
    expect(link.status, 'Viewing');
    await link.toggleControl();
    expect(link.controlling, isTrue);
    expect(remote.sent, isEmpty);
    expect(remote.asked, isNot(contains('close')));
    expect(host.dials, 1);
    link.dispose();
  });

  testWidgets('a screen that never becomes ready is given up for the list on '
      'the same link', (tester) async {
    final remote = FakeRemote(rows: sampleSessions, screen: _screen('ready'));
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    int reads() => remote.asked.where((request) => request == 'frame').length;
    remote.failing['frame'] = _notReady;
    await tester.pump(_tick);
    final before = reads();
    for (final (attempt, wait) in const [500, 1000, 2000, 4000, 8000].indexed) {
      expect(link.selected, isNotNull);
      await tester.pump(Duration(milliseconds: wait - 1));
      expect(reads(), before + attempt, reason: 'read before ${wait}ms');
      await tester.pump(const Duration(milliseconds: 1));
      expect(reads(), before + attempt + 1, reason: 'not read at ${wait}ms');
    }
    expect(link.selected, isNull);
    expect(link.waitingForFrame, isFalse);
    expect(link.online, isTrue);
    expect(link.busy, isFalse);
    expect(link.error, _notReady.message);
    expect(remote.asked, contains('detach'));
    await tester.pump(const Duration(minutes: 1));
    expect(reads(), before + 5);
    expect(host.dials, 1);

    remote.failing.clear();
    await link.open(link.sessions.first);
    expect(link.error, isNull);
    expect(transcriptOf(link.frame!), contains('ready'));
    link.dispose();
  });

  testWidgets('a screen the computer refuses to send returns to the list on '
      'the same link with the reason, and is not asked for again', (
    tester,
  ) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    // One stroke is crossing the link and one waits behind it.
    final crossing = remote.held = Completer<void>();
    link.type('a');
    link.type('b');
    const refused = Failure(
      code: FailureCode.refused,
      message:
          'That computer refused, for a reason this version of the app has no '
          'words for.',
    );
    remote.failing['frame'] = refused;
    int reads() => remote.asked.where((request) => request == 'frame').length;
    final before = reads();
    await tester.pump(_tick);
    expect(link.online, isTrue);
    expect(link.busy, isFalse);
    expect(link.status, 'Connected');
    expect(link.selected, isNull);
    expect(link.canType, isFalse);
    expect(link.error, refused.message);
    expect(remote.asked, contains('detach'));

    crossing.complete();
    await tester.pump(const Duration(minutes: 1));
    expect(remote.sent, ['a']);
    expect(reads(), before + 1);
    expect(remote.asked, isNot(contains('close')));
    expect(link.retrying, isFalse);
    expect(host.dials, 1);
    expect(link.error, refused.message);

    remote.failing.clear();
    await link.open(link.sessions.first);
    expect(link.error, isNull);
    expect(transcriptOf(link.frame!), contains('ready'));
    link.dispose();
  });

  testWidgets('the notice of a session lost with its link is not put on a '
      'newer link the user made meanwhile', (tester) async {
    final first = FakeRemote(rows: sampleSessions, screen: _screen('ready'));
    final fallback = FakeRemote(rows: sampleSessions)
      ..unanswered['sessions'] = Completer<void>();
    final newer = FakeRemote(rows: sampleSessions);
    final host = FakeHost()..answers.addAll([first, fallback, newer]);
    final link = await _opened(host);

    first.failing['frame'] = _ended;
    first.failing['detach'] = _lost;
    await tester.pump(_tick);
    expect(fallback.asked, contains('sessions'));
    await link.connect(demoHost);
    expect(host.dials, 3);
    expect(link.online, isTrue);

    fallback.unanswered.remove('sessions')!.complete();
    await tester.pump();
    expect(link.online, isTrue);
    expect(link.error, isNull);
    link.dispose();
  });

  testWidgets('input the computer could not confirm ends the link and waits '
      'for the user', (tester) async {
    final remote = FakeRemote(
      rows: sampleSessions,
      screen: _screen('ready', control: controllingState),
    );
    final host = FakeHost()..answers.add(remote);
    final link = await _opened(host);

    remote.failing['sendText'] = const Failure(
      code: FailureCode.inputUncertain,
      message: 'Delivery is uncertain.',
      inputUncertain: true,
    );
    expect(await link.sendText('rm -rf build', submit: true), isFalse);
    expect(link.online, isFalse);
    expect(link.status, 'Disconnected');
    // The warning says it; the failure's own words would say it twice.
    expect(link.error, isNull);
    expect(link.deliveryWarning, contains(sampleSessions.first.title));
    expect(link.retrying, isFalse);
    await tester.pump(const Duration(minutes: 1));
    expect(host.dials, 1);
    link.dispose();
  });
}
