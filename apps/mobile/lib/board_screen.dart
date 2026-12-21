import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'connection.dart';
import 'src/rust/api/simple.dart';
import 'theme.dart';
import 'widgets.dart';

/// What a lane is called, as the computer's own board calls it.
String laneName(BoardQueue queue) => switch (queue) {
  BoardQueue.backlog => 'Backlog',
  BoardQueue.ready => 'Ready',
  BoardQueue.inProgress => 'In progress',
  BoardQueue.blocked => 'Blocked',
  BoardQueue.done => 'Done',
};

/// The lane a board opens on: work under way, else what could be started,
/// else whatever there is.
BoardQueue openingLane(List<LaneView> lanes) {
  for (final queue in const [
    BoardQueue.inProgress,
    BoardQueue.ready,
    BoardQueue.blocked,
    BoardQueue.backlog,
    BoardQueue.done,
  ]) {
    if (lanes.any((lane) => lane.queue == queue && lane.total > 0)) {
      return queue;
    }
  }
  return BoardQueue.ready;
}

/// How long ago an issue changed, or null when its time cannot be read.
String? issueAge(String updatedAt, DateTime now) {
  final at = DateTime.tryParse(updatedAt);
  if (at == null) return null;
  final since = now.difference(at);
  if (since.inMinutes < 1) return 'now';
  if (since.inHours < 1) return '${since.inMinutes}m';
  if (since.inDays < 1) return '${since.inHours}h';
  if (since.inDays < 60) return '${since.inDays}d';
  return '${since.inDays ~/ 30}mo';
}

String _counted(int count, String one, String many) =>
    count == 1 ? '1 $one' : '$count $many';

/// The issue board of the open session's project, one lane at a time: the
/// lanes as entries with their counts, and the chosen lane's issues as rows
/// beneath them. It shows what the computer's board shows and changes
/// nothing: an issue opens to its full title and what blocks it.
class BoardScreen extends StatefulWidget {
  const BoardScreen(this.connection, {super.key});
  final Connection connection;

  @override
  State<BoardScreen> createState() => _BoardScreenState();
}

class _BoardScreenState extends State<BoardScreen> {
  Connection get _link => widget.connection;
  // The lane chosen here; until one is, the board picks where to open.
  BoardQueue? _chosen;

  void _open(IssueView issue, LaneView lane, List<LaneView> lanes) =>
      showModalBottomSheet<void>(
        context: context,
        isScrollControlled: true,
        builder: (context) => _IssueSheet(issue, lane.queue, lanes),
      );

  Widget _row(IssueView issue, int index, LaneView lane, List<LaneView> lanes) {
    final age = issueAge(issue.updatedAt, DateTime.now());
    final blockers = issue.blockers.length;
    return RowTile(
      key: ValueKey('issue-${issue.id}'),
      first: index == 0,
      title: issue.title,
      titleLines: 2,
      detail: DataText([issue.id, 'P${issue.priority}', ?age].join(' · ')),
      trailing: blockers == 0 || lane.queue == BoardQueue.done
          ? null
          : ConstrainedBox(
              constraints: BoxConstraints(
                maxWidth: largeText(context) ? double.infinity : 120,
              ),
              child: StateMark(
                _counted(blockers, 'blocker', 'blockers'),
                Tone.attention,
              ),
            ),
      onTap: () => _open(issue, lane, lanes),
    );
  }

  /// Why the board is out of date, when it is.
  Widget? _notice(BoardHeadView? head) {
    if (!_link.online) {
      return const Notice(
        'Not connected. This is the last board received.',
        tone: Tone.attention,
      );
    }
    final problem = head?.problem;
    if (problem == null) return null;
    return Notice(
      'This is the last board the computer could read. $problem',
      tone: Tone.attention,
    );
  }

  List<Widget> _body(BoardHeadView? head, List<LaneView> lanes) {
    Widget words(String text) => Padding(
      padding: const EdgeInsets.fromLTRB(20, 28, 20, 0),
      child: Text(text, style: Face.body),
    );
    if (lanes.isEmpty) {
      // A board that is described has issues on their way here.
      return [
        words(
          head == null
              ? 'This project has no Beads board.'
              : 'Reading the board.',
        ),
      ];
    }
    final chosen = _chosen ?? openingLane(lanes);
    final lane = lanes.firstWhere(
      (lane) => lane.queue == chosen,
      orElse: () => lanes.first,
    );
    final hidden = lane.total - lane.issues.length;
    return [
      Padding(
        padding: const EdgeInsets.fromLTRB(16, 16, 16, 12),
        child: Wrap(
          spacing: 8,
          runSpacing: 8,
          children: [
            for (final item in lanes)
              LaneEntry(
                key: ValueKey('lane-${item.queue.name}'),
                lane: item,
                selected: item.queue == lane.queue,
                onTap: () => setState(() => _chosen = item.queue),
              ),
          ],
        ),
      ),
      if (lane.issues.isEmpty)
        words('Nothing is in ${laneName(lane.queue)}.')
      else
        for (final (index, issue) in lane.issues.indexed)
          _row(issue, index, lane, lanes),
      if (hidden > 0)
        Padding(
          padding: const EdgeInsets.fromLTRB(20, 16, 20, 0),
          child: Text(
            'Showing the first ${lane.issues.length} of ${lane.total}.',
            style: Face.caption,
          ),
        ),
    ];
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: _link,
    builder: (context, _) {
      final head = _link.project?.board;
      final lanes = _link.lanes;
      final notice = _notice(head);
      return Scaffold(
        body: SafeArea(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              ScreenHeader(
                title: 'Beads',
                onBack: _link.closeBoard,
                detail: DataText(
                  [?_link.selected?.workspace, ?_link.host?.label].join(' · '),
                ),
              ),
              // Running while the board's issues are on their way here.
              Activity(_link.online && head != null && lanes.isEmpty),
              ?notice,
              Expanded(
                child: ListView(
                  padding: const EdgeInsets.only(bottom: 24),
                  children: _body(head, lanes),
                ),
              ),
            ],
          ),
        ),
      );
    },
  );
}

/// One lane of the board as an entry: its name and how many issues it
/// holds. The chosen one is outlined, as a window's chosen workspace is.
class LaneEntry extends StatelessWidget {
  const LaneEntry({
    super.key,
    required this.lane,
    required this.selected,
    required this.onTap,
  });
  final LaneView lane;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final name = laneName(lane.queue);
    return Semantics(
      button: true,
      selected: selected,
      label: '$name, ${_counted(lane.total, 'issue', 'issues')}',
      onTap: onTap,
      excludeSemantics: true,
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(4),
        child: Container(
          constraints: const BoxConstraints(minHeight: 44, minWidth: 64),
          padding: const EdgeInsets.symmetric(horizontal: 12),
          decoration: BoxDecoration(
            color: selected ? Shade.windowGround : null,
            border: Border.all(
              color: selected ? Shade.dim : Shade.edge,
              width: selected ? 1.5 : 1,
            ),
            borderRadius: BorderRadius.circular(4),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Flexible(
                child: Text(
                  name,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: Face.title.copyWith(
                    fontSize: 14,
                    color: selected ? Shade.text : Shade.dim,
                  ),
                ),
              ),
              const SizedBox(width: 8),
              Text('${lane.total}', style: Face.data),
            ],
          ),
        ),
      ),
    );
  }
}

/// One issue in full: the title a row cuts short, where it stands, and the
/// issues it waits on by name. The id can be copied, to use in the session.
class _IssueSheet extends StatelessWidget {
  const _IssueSheet(this.issue, this.queue, this.lanes);
  final IssueView issue;
  final BoardQueue queue;
  final List<LaneView> lanes;

  Widget _fact(String label, String value) => Padding(
    padding: const EdgeInsets.only(bottom: 12),
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(label, style: Face.tag),
        const SizedBox(height: 2),
        Text(value, style: Face.data.copyWith(fontSize: 13, color: Shade.text)),
      ],
    ),
  );

  @override
  Widget build(BuildContext context) {
    final age = issueAge(issue.updatedAt, DateTime.now());
    // A blocker on this board is named; one that is not keeps its id alone.
    final known = {
      for (final lane in lanes)
        for (final item in lane.issues) item.id: (item.title, lane.queue),
    };
    return SheetBody(
      title: issue.title,
      children: [
        _fact(
          'Issue',
          [
            issue.id,
            'P${issue.priority}',
            laneName(queue),
            if (age != null) age == 'now' ? 'changed just now' : '$age ago',
          ].join(' · '),
        ),
        if (issue.epic != null) _fact('Epic', issue.epic!),
        for (final blocker in issue.blockers)
          _fact('Waits on', switch (known[blocker]) {
            (final title, final lane) => '$blocker · ${laneName(lane)}\n$title',
            null => blocker,
          }),
        const SizedBox(height: 4),
        OutlinedButton(
          key: const ValueKey('copy-issue-id'),
          onPressed: () {
            Clipboard.setData(ClipboardData(text: issue.id));
            Navigator.pop(context);
          },
          child: const Text('Copy issue id'),
        ),
      ],
    );
  }
}
