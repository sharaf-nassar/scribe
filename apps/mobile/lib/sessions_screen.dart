import 'package:flutter/material.dart';

import 'connection.dart';
import 'src/rust/api/simple.dart';
import 'theme.dart';
import 'widgets.dart';

/// A path as short as it can be while still naming the place.
String shortPath(String path) {
  final home = RegExp(r'^/(?:home|Users)/[^/]+').firstMatch(path);
  return home == null ? path : '~${path.substring(home.end)}';
}

/// One computer's open sessions, with the ones waiting on a person first.
class SessionsScreen extends StatefulWidget {
  const SessionsScreen(this.connection, {super.key});
  final Connection connection;

  @override
  State<SessionsScreen> createState() => _SessionsScreenState();
}

class _SessionsScreenState extends State<SessionsScreen> {
  final _filter = TextEditingController();
  Connection get _link => widget.connection;

  @override
  void dispose() {
    _filter.dispose();
    super.dispose();
  }

  Widget _row(SessionRow item, bool first, Set<String> repeated) {
    final state = agentState(item.state);
    final place = [
      if (item.cwd != null) shortPath(item.cwd!),
      // Sessions that share a title stay distinguishable.
      if (repeated.contains(item.title))
        item.id.length >= 8 ? item.id.substring(0, 8) : item.id,
    ].join('  ');
    return RowTile(
      key: ValueKey('session-${item.id}'),
      first: first,
      title: item.title,
      detail: place.isEmpty ? null : DataText(place),
      trailing: state == null
          ? const GlyphIcon(Glyph.chevron, size: 16, color: Shade.quiet)
          : ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 150),
              child: StateMark(
                state.label,
                state.tone,
                pulse: item.state == 'Processing',
              ),
            ),
      onTap: _link.busy ? null : () => _link.open(item),
    );
  }

  List<Widget> _list() {
    final query = _filter.text.trim().toLowerCase();
    final rows = [
      for (final item in _link.sessions)
        if ('${item.title} ${item.workspace ?? ''} ${item.cwd ?? ''}'
            .toLowerCase()
            .contains(query))
          item,
    ];
    final titles = <String>{}, repeated = <String>{};
    for (final item in rows) {
      if (!titles.add(item.title)) repeated.add(item.title);
    }
    final waiting = rows.where((item) => needsYou(item.state)).toList();
    final groups = <String, List<SessionRow>>{};
    for (final item in rows) {
      if (!needsYou(item.state)) {
        (groups[item.workspace ?? 'Other'] ??= []).add(item);
      }
    }
    if (rows.isEmpty) {
      return [
        Padding(
          padding: const EdgeInsets.fromLTRB(20, 32, 20, 0),
          child: Text(
            query.isEmpty
                ? 'No sessions are open on ${_link.host?.label ?? 'this computer'}. Open a terminal there and it will appear here.'
                : 'No session matches "${_filter.text.trim()}".',
            style: Face.caption,
          ),
        ),
      ];
    }
    return [
      if (waiting.isNotEmpty) ...[
        const SectionLabel('Needs you'),
        for (final (index, item) in waiting.indexed)
          _row(item, index == 0, repeated),
      ],
      for (final entry in groups.entries) ...[
        SectionLabel(entry.key),
        for (final (index, item) in entry.value.indexed)
          _row(item, index == 0, repeated),
      ],
    ];
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: _link,
    builder: (context, _) {
      final host = _link.host;
      final online = _link.online;
      final count = _link.sessions.length;
      final dialing = !online && (_link.busy || _link.retrying);
      return Scaffold(
        body: SafeArea(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              ScreenHeader(
                title: host?.label ?? '',
                onBack: _link.leaveHost,
                detail: Semantics(
                  liveRegion: true,
                  child: online
                      ? StateMark(
                          count == 1
                              ? 'Connected · 1 session'
                              : 'Connected · $count sessions',
                          Tone.ok,
                        )
                      : StateMark(
                          dialing ? 'Connecting' : 'Not connected',
                          Tone.quiet,
                        ),
                ),
              ),
              Activity(_link.busy),
              if (_link.deliveryWarning != null)
                Notice(
                  _link.deliveryWarning!,
                  tone: Tone.attention,
                  action: 'Checked',
                  onAction: _link.acknowledgeDelivery,
                ),
              if (_link.error != null)
                Notice(
                  _link.error!,
                  action: 'Dismiss',
                  onAction: () => _link.report(null),
                ),
              if (online)
                Expanded(
                  child: ListView(
                    padding: const EdgeInsets.only(bottom: 24),
                    keyboardDismissBehavior:
                        ScrollViewKeyboardDismissBehavior.onDrag,
                    children: [
                      Container(
                        height: 44,
                        margin: const EdgeInsets.fromLTRB(16, 12, 16, 0),
                        padding: const EdgeInsets.only(left: 12),
                        decoration: BoxDecoration(
                          border: Border.all(color: Shade.edge),
                          borderRadius: BorderRadius.circular(4),
                        ),
                        child: Row(
                          children: [
                            const GlyphIcon(Glyph.search, size: 18),
                            const SizedBox(width: 10),
                            Expanded(
                              child: TextField(
                                key: const ValueKey('session-filter'),
                                controller: _filter,
                                onChanged: (_) => setState(() {}),
                                autocorrect: false,
                                textInputAction: TextInputAction.search,
                                style: Face.title.copyWith(
                                  fontWeight: FontWeight.w400,
                                ),
                                decoration: const InputDecoration(
                                  hintText: 'Find a session',
                                  border: InputBorder.none,
                                  enabledBorder: InputBorder.none,
                                  focusedBorder: InputBorder.none,
                                  contentPadding: EdgeInsets.zero,
                                ),
                              ),
                            ),
                          ],
                        ),
                      ),
                      ..._list(),
                    ],
                  ),
                )
              else
                Expanded(
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(20, 28, 20, 0),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Semantics(
                          liveRegion: true,
                          child: Text(
                            dialing ? _link.status : 'Not connected.',
                            style: Face.body,
                          ),
                        ),
                        if (!dialing) ...[
                          const SizedBox(height: 20),
                          FilledButton(
                            onPressed: host == null
                                ? null
                                : () => _link.connect(host),
                            child: const Text('Connect again'),
                          ),
                        ],
                      ],
                    ),
                  ),
                ),
            ],
          ),
        ),
      );
    },
  );
}
