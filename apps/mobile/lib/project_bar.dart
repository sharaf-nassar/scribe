import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'connection.dart';
import 'src/rust/api/simple.dart';
import 'theme.dart';
import 'widgets.dart';

/// How a state reads on the phone: its word, its colour, and a dot that
/// breathes while a run is going and is a ring before it has started.
typedef RunLook = ({String label, Tone tone, bool pulse, bool hollow});

RunLook runState(RunState state, {bool stale = false}) => switch (state) {
  RunState.queued => (
    label: 'Queued',
    tone: Tone.quiet,
    pulse: false,
    hollow: true,
  ),
  RunState.running => (
    label: 'Running',
    tone: Tone.live,
    pulse: !stale,
    hollow: false,
  ),
  RunState.passed => (
    label: 'Passed',
    tone: Tone.ok,
    pulse: false,
    hollow: false,
  ),
  RunState.failed => (
    label: 'Failed',
    tone: Tone.error,
    pulse: false,
    hollow: false,
  ),
  RunState.cancelled => (
    label: 'Cancelled',
    tone: Tone.quiet,
    pulse: false,
    hollow: false,
  ),
  RunState.unknown => (
    label: 'Unknown',
    tone: Tone.quiet,
    pulse: false,
    hollow: false,
  ),
};

/// A push's runs taken together. One the computer could not refresh says
/// so instead of repeating a state that may no longer hold.
RunLook headState(CiHeadView head) => head.stale
    ? (label: 'Stale', tone: Tone.attention, pulse: false, hollow: false)
    : runState(head.state);

StateMark runMark(RunLook look) =>
    StateMark(look.label, look.tone, pulse: look.pulse, hollow: look.hollow);

/// Prefer a push known to be active, then one last seen active,
/// then one that failed, then the newest.
CiHeadView leadHead(List<CiHeadView> heads) {
  final active = heads.where(
    (head) => head.state == RunState.running || head.state == RunState.queued,
  );
  return active.firstWhere(
    (head) => !head.stale,
    orElse: () =>
        active.firstOrNull ??
        heads.firstWhere(
          (head) => head.state == RunState.failed,
          orElse: () => heads.first,
        ),
  );
}

/// What a board holds, by what is open on it. [brief] keeps only the first
/// of those, for a bar the board shares with the runs.
String boardSummary(BoardHeadView board, {bool brief = false}) {
  final totals = board.totals;
  final open = [
    if (totals.inProgress > 0) '${totals.inProgress} in progress',
    if (totals.ready > 0) '${totals.ready} ready',
    if (totals.blocked > 0) '${totals.blocked} blocked',
  ];
  if (open.isNotEmpty) return brief ? open.first : open.join(' · ');
  return totals.backlog > 0 ? '${totals.backlog} in backlog' : 'nothing open';
}

/// A length of time as a run reports it.
String span(int seconds) {
  if (seconds < 60) return '${seconds < 0 ? 0 : seconds}s';
  if (seconds < 3600) return '${seconds ~/ 60}m ${seconds % 60}s';
  return '${seconds ~/ 3600}h ${seconds % 3600 ~/ 60}m';
}

/// How long a run has been going or took, at [now] seconds since 1970.
String runTiming(WorkflowView run, int now, {bool stale = false}) {
  if (run.state == RunState.queued) return 'not started';
  if (run.state == RunState.unknown) return 'timing unavailable';
  final started = run.startedAt;
  if (started == null) return 'start time unavailable';
  final updated = run.updatedAt;
  if (run.state == RunState.running) {
    if (!stale) return 'for ${span(now - started)}';
    return updated == null
        ? 'last check time unavailable'
        : 'for ${span(updated - started)} at last check';
  }
  return updated == null
      ? 'finish time unavailable'
      : 'took ${span(updated - started)}';
}

/// One line under a session's header for what its project shows: the state
/// of its CI runs and what its issue board holds. Each half opens the rest.
/// It takes no room in a project that has neither.
class ProjectBar extends StatelessWidget {
  const ProjectBar(
    this.connection, {
    super.key,
    required this.onRuns,
    required this.onBoard,
  });
  final Connection connection;
  final VoidCallback onRuns;
  final VoidCallback onBoard;

  @override
  Widget build(BuildContext context) {
    final heads = connection.project?.ci ?? const <CiHeadView>[];
    final board = connection.project?.board;
    if (heads.isEmpty && board == null) return const SizedBox.shrink();
    return DecoratedBox(
      decoration: const BoxDecoration(
        border: Border(bottom: BorderSide(color: Shade.hairline)),
      ),
      child: LayoutBuilder(
        builder: (context, box) {
          // Two halves share the line while each has room for its words:
          // on a narrow phone or at large text one goes above the other.
          final scale = MediaQuery.textScalerOf(context).scale(10) / 10;
          final shared =
              heads.isNotEmpty && board != null && box.maxWidth / scale >= 340;
          final parts = [
            if (heads.isNotEmpty) _runs(heads),
            if (board != null) _board(board, brief: shared),
          ];
          if (!shared) {
            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: parts,
            );
          }
          return IntrinsicHeight(
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Expanded(child: parts.first),
                const VerticalDivider(
                  width: 1,
                  thickness: 1,
                  color: Shade.hairline,
                ),
                Expanded(child: parts.last),
              ],
            ),
          );
        },
      ),
    );
  }

  Widget _runs(List<CiHeadView> heads) {
    final lead = leadHead(heads);
    final state = headState(lead);
    final others = heads.length - 1;
    return _Part(
      key: const ValueKey('project-ci'),
      spoken:
          'CI ${state.label.toLowerCase()} on ${lead.branch}'
          '${others == 0 ? '' : ', and $others more'}. Show runs.',
      onTap: onRuns,
      dot: StatusDot(
        toneColor(state.tone),
        pulse: state.pulse,
        hollow: state.hollow,
      ),
      label: 'CI ${state.label.toLowerCase()}',
      color: toneColor(state.tone),
      text: others == 0 ? lead.branch : '${lead.branch} +$others',
    );
  }

  Widget _board(BoardHeadView board, {required bool brief}) => _Part(
    key: const ValueKey('project-board'),
    spoken: 'Beads, ${boardSummary(board)}. Show the board.',
    onTap: onBoard,
    label: 'Beads',
    color: Shade.dim,
    text: boardSummary(board, brief: brief),
  );
}

/// One half of the bar: a state or a name, then what there is to say about
/// it, as one line that is cut short as a whole when it cannot all fit.
class _Part extends StatelessWidget {
  const _Part({
    super.key,
    required this.spoken,
    required this.onTap,
    required this.label,
    required this.color,
    required this.text,
    this.dot,
  });
  final String spoken;
  final VoidCallback onTap;
  final Widget? dot;
  final String label;
  final Color color;
  final String text;

  @override
  Widget build(BuildContext context) => Semantics(
    button: true,
    label: spoken,
    onTap: onTap,
    excludeSemantics: true,
    child: InkWell(
      onTap: onTap,
      child: ConstrainedBox(
        constraints: const BoxConstraints(minHeight: 44),
        child: Padding(
          padding: const EdgeInsets.fromLTRB(20, 6, 10, 6),
          child: Row(
            children: [
              if (dot != null) ...[dot!, const SizedBox(width: 6)],
              Expanded(
                child: Text.rich(
                  TextSpan(
                    children: [
                      TextSpan(
                        text: label,
                        style: Face.tag.copyWith(color: color),
                      ),
                      TextSpan(text: '  $text', style: Face.data),
                    ],
                  ),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
              const GlyphIcon(Glyph.chevron, size: 14, color: Shade.quiet),
            ],
          ),
        ),
      ),
    ),
  );
}

/// Show every push the computer is showing runs for, with each of its
/// workflows. Tapping a workflow copies the link to its run.
Future<void> showCiRuns(BuildContext context, Connection connection) =>
    showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      builder: (context) => CiSheet(connection),
    );

class CiSheet extends StatefulWidget {
  const CiSheet(this.connection, {super.key});
  final Connection connection;

  @override
  State<CiSheet> createState() => _CiSheetState();
}

class _CiSheetState extends State<CiSheet> {
  Timer? _tick;
  String? _copied;

  @override
  void initState() {
    super.initState();
    // A fresh running workflow's time moves between the computer's reports.
    _tick = Timer.periodic(const Duration(seconds: 1), (_) => setState(() {}));
  }

  @override
  void dispose() {
    _tick?.cancel();
    super.dispose();
  }

  Future<void> _copy(WorkflowView run) async {
    await Clipboard.setData(ClipboardData(text: run.link!));
    if (mounted) setState(() => _copied = run.name);
  }

  List<Widget> _head(CiHeadView head, int now) => [
    Padding(
      padding: const EdgeInsets.fromLTRB(20, 16, 20, 8),
      child: Row(
        children: [
          Expanded(
            child: Semantics(
              header: true,
              child: Text(
                '${head.branch} · ${head.sha}',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: Face.data.copyWith(color: Shade.dim),
              ),
            ),
          ),
          const SizedBox(width: 12),
          runMark(headState(head)),
        ],
      ),
    ),
    if (head.stale)
      const Padding(
        padding: EdgeInsets.fromLTRB(20, 0, 20, 8),
        child: Text(
          'The computer could not refresh these runs. This is the last it knew.',
          style: Face.caption,
        ),
      ),
    for (final (index, run) in head.workflows.indexed)
      RowTile(
        first: index == 0,
        title: run.name,
        detail: DataText(runTiming(run, now, stale: head.stale)),
        trailing: ConstrainedBox(
          constraints: BoxConstraints(
            maxWidth: largeText(context) ? double.infinity : 130,
          ),
          child: runMark(runState(run.state, stale: head.stale)),
        ),
        onTap: run.link == null ? null : () => unawaited(_copy(run)),
      ),
  ];

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: widget.connection,
    builder: (context, _) {
      final heads = widget.connection.project?.ci ?? const <CiHeadView>[];
      final now = DateTime.now().millisecondsSinceEpoch ~/ 1000;
      final linked = heads.any(
        (head) => head.workflows.any((run) => run.link != null),
      );
      return SafeArea(
        child: SingleChildScrollView(
          padding: const EdgeInsets.only(top: 24, bottom: 16),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Padding(
                padding: const EdgeInsets.symmetric(horizontal: 20),
                child: Semantics(
                  header: true,
                  child: Text(
                    'CI runs',
                    style: Face.title.copyWith(
                      fontSize: 19,
                      letterSpacing: -0.2,
                    ),
                  ),
                ),
              ),
              if (heads.isEmpty)
                const Padding(
                  padding: EdgeInsets.fromLTRB(20, 12, 20, 8),
                  child: Text(
                    'The computer is no longer showing any runs.',
                    style: Face.body,
                  ),
                ),
              for (final head in heads) ..._head(head, now),
              if (_copied != null)
                Notice(
                  'Copied the link to $_copied.',
                  key: const ValueKey('run-link-copied'),
                  tone: Tone.ok,
                )
              else if (linked)
                const Padding(
                  padding: EdgeInsets.fromLTRB(20, 16, 20, 0),
                  child: Text(
                    'Tap a run to copy its link.',
                    style: Face.caption,
                  ),
                ),
            ],
          ),
        ),
      );
    },
  );
}
