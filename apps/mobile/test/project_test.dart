import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/board_screen.dart';
import 'package:scribe_mobile/project_bar.dart';
import 'package:scribe_mobile/src/rust/api/simple.dart';

CiHeadView _head(String branch, RunState state, {bool stale = false}) =>
    CiHeadView(
      branch: branch,
      sha: 'abc1234',
      state: state,
      stale: stale,
      workflows: const [],
    );

BoardHeadView _board({
  int backlog = 0,
  int ready = 0,
  int inProgress = 0,
  int blocked = 0,
}) => BoardHeadView(
  revision: BigInt.one,
  totals: BoardTotals(
    backlog: backlog,
    ready: ready,
    inProgress: inProgress,
    blocked: blocked,
    done: 9,
  ),
);

LaneView _lane(BoardQueue queue, int total) =>
    LaneView(queue: queue, total: total, issues: const []);

void main() {
  test('the bar speaks for the push that most needs looking at', () {
    final passed = _head('old', RunState.passed);
    final failed = _head('fix', RunState.failed);
    final queued = _head('next', RunState.queued);
    expect(leadHead([passed, failed, queued]).branch, 'next');
    expect(leadHead([passed, failed]).branch, 'fix');
    expect(
      leadHead([passed, _head('older', RunState.cancelled)]).branch,
      'old',
    );
    // A push the computer lost track of says so in place of its last state.
    expect(
      headState(_head('main', RunState.running, stale: true)).label,
      'Stale',
    );
    expect(headState(failed).label, 'Failed');
  });

  test('a board is summed up by what is open on it', () {
    expect(
      boardSummary(_board(ready: 4, inProgress: 2, blocked: 1)),
      '2 in progress · 4 ready · 1 blocked',
    );
    expect(
      boardSummary(_board(ready: 4, inProgress: 2, blocked: 1), brief: true),
      '2 in progress',
    );
    expect(boardSummary(_board(ready: 1, blocked: 3), brief: true), '1 ready');
    expect(boardSummary(_board(ready: 1)), '1 ready');
    expect(boardSummary(_board(backlog: 7)), '7 in backlog');
    expect(boardSummary(_board()), 'nothing open');
  });

  test('a run says how long it has been going or took', () {
    WorkflowView run(RunState state, {int? started, int? updated}) =>
        WorkflowView(
          name: 'CI',
          state: state,
          startedAt: started,
          updatedAt: updated,
        );
    expect(runTiming(run(RunState.queued), 500), 'not started');
    expect(runTiming(run(RunState.running, started: 360), 500), 'for 2m 20s');
    expect(
      runTiming(run(RunState.passed, started: 100, updated: 142), 500),
      'took 42s',
    );
    expect(runTiming(run(RunState.failed, started: 100), 500), '');
    expect(span(3600 + 125), '1h 2m');
    // A phone whose clock is behind the computer's never counts backwards.
    expect(runTiming(run(RunState.running, started: 600), 500), 'for 0s');
  });

  test('a board opens on work under way, then on what could be started', () {
    final lanes = [
      _lane(BoardQueue.backlog, 3),
      _lane(BoardQueue.ready, 2),
      _lane(BoardQueue.inProgress, 1),
      _lane(BoardQueue.blocked, 0),
      _lane(BoardQueue.done, 8),
    ];
    expect(openingLane(lanes), BoardQueue.inProgress);
    expect(
      openingLane([...lanes]..[2] = _lane(BoardQueue.inProgress, 0)),
      BoardQueue.ready,
    );
    expect(openingLane([_lane(BoardQueue.done, 8)]), BoardQueue.done);
    expect(openingLane(const []), BoardQueue.ready);
  });

  test('an issue says how long ago it changed', () {
    final now = DateTime.utc(2026, 12, 20, 12);
    expect(issueAge('2026-12-20T11:59:40Z', now), 'now');
    expect(issueAge('2026-12-20T11:15:00Z', now), '45m');
    expect(issueAge('2026-12-20T03:00:00-08:00', now), '1h');
    expect(issueAge('2026-12-17T11:00:00.123456Z', now), '3d');
    expect(issueAge('2026-06-20T12:00:00Z', now), '6mo');
    expect(issueAge('', now), isNull);
    expect(issueAge('last week', now), isNull);
  });
}
