import 'package:flutter/material.dart';

import 'connection.dart';
import 'src/rust/api/simple.dart';
import 'theme.dart';
import 'widgets.dart';
import 'window_map.dart';

/// A path as short as it can be while still naming the place.
String shortPath(String path) {
  final home = RegExp(r'^/(?:home|Users)/[^/]+').firstMatch(path);
  return home == null ? path : '~${path.substring(home.end)}';
}

/// One session as a row: its title, where it is, and its agent's state.
class SessionTile extends StatelessWidget {
  const SessionTile(
    this.connection,
    this.item, {
    super.key,
    this.first = false,
    this.showId = false,
  });
  final Connection connection;
  final SessionRow item;
  final bool first;

  /// Sessions that share a title stay distinguishable.
  final bool showId;

  @override
  Widget build(BuildContext context) {
    final state = agentState(item.state);
    final place = [
      if (item.cwd != null) shortPath(item.cwd!),
      if (showId) item.id.length >= 8 ? item.id.substring(0, 8) : item.id,
    ].join('  ');
    return RowTile(
      key: ValueKey('session-${item.id}'),
      first: first,
      title: item.title,
      detail: place.isEmpty ? null : DataText(place),
      trailing: state == null
          ? const GlyphIcon(Glyph.chevron, size: 16, color: Shade.quiet)
          : ConstrainedBox(
              // Stacked under the title at large text, it has the row's width.
              constraints: BoxConstraints(
                maxWidth: largeText(context) ? double.infinity : 150,
              ),
              child: StateMark(
                state.label,
                state.tone,
                pulse: item.state == AgentState.processing,
              ),
            ),
      onTap: connection.busy ? null : () => connection.open(item),
    );
  }
}

/// Every pane of every tab of [window], in the host's order.
Iterable<PaneView> panesOf(WindowView window) sync* {
  for (final workspace in window.workspaces) {
    for (final tab in workspace.tabs) {
      yield* tab.panes;
    }
  }
}

/// The workspace of [window] this phone is showing: the one chosen, or the
/// window's first.
WorkspaceView? shownWorkspace(WindowView window, Map<String, String> shown) {
  if (window.workspaces.isEmpty) return null;
  final chosen = shown[window.id];
  return window.workspaces.firstWhere(
    (item) => item.id == chosen,
    orElse: () => window.workspaces.first,
  );
}

/// The panes [window] is showing: the shown tab of its shown workspace.
List<PaneView> shownPanes(
  WindowView window,
  Map<String, String> workspaces,
  Map<String, int> tabs,
) {
  final workspace = shownWorkspace(window, workspaces);
  if (workspace == null || workspace.tabs.isEmpty) return const [];
  return workspace.tabs[WorkspaceMap.shownTab(workspace, tabs)].panes;
}

/// One computer's windows under the sessions that are waiting on a person.
/// A window lists its workspaces as entries and draws only the chosen one
/// beneath them, full width, however many workspaces it holds. In that
/// picture a tab switches what is shown and a pane opens its session. Typing in the search field turns
/// the screen into a flat list of matching sessions, which is also all a
/// computer too old to describe its windows can offer.
class WindowsScreen extends StatefulWidget {
  const WindowsScreen(this.connection, {super.key});
  final Connection connection;

  @override
  State<WindowsScreen> createState() => _WindowsScreenState();
}

class _WindowsScreenState extends State<WindowsScreen> {
  final _filter = TextEditingController();
  Connection get _link => widget.connection;

  @override
  void dispose() {
    _link.want(this, const {});
    _filter.dispose();
    super.dispose();
  }

  List<Widget> _list(String query) {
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
    if (rows.isEmpty) return [_empty(query)];
    Widget tile(SessionRow item, int index) => SessionTile(
      _link,
      item,
      first: index == 0,
      showId: repeated.contains(item.title),
    );
    return [
      if (waiting.isNotEmpty) ...[
        const SectionLabel('Needs you'),
        for (final (index, item) in waiting.indexed) tile(item, index),
      ],
      for (final entry in groups.entries) ...[
        SectionLabel(entry.key),
        for (final (index, item) in entry.value.indexed) tile(item, index),
      ],
      if (!_link.layoutAvailable && query.isEmpty)
        const Padding(
          padding: EdgeInsets.fromLTRB(20, 24, 20, 0),
          child: Text(
            'Update Scribe on this computer to see its windows here.',
            style: Face.caption,
          ),
        ),
    ];
  }

  Widget _empty(String query) => Padding(
    padding: const EdgeInsets.fromLTRB(20, 32, 20, 0),
    child: Text(
      query.isEmpty
          ? 'No sessions are open on ${_link.host?.label ?? 'this computer'}. Open a terminal there and it will appear here.'
          : 'No session matches "${_filter.text.trim()}".',
      style: Face.caption,
    ),
  );

  List<Widget> _windows(Map<String, SessionRow> sessions) {
    final placed = {
      for (final window in _link.windows)
        for (final pane in panesOf(window)) pane.sessionId,
    };
    final waiting = [
      for (final item in _link.sessions)
        if (needsYou(item.state)) item,
    ];
    final loose = [
      for (final item in _link.sessions)
        if (!placed.contains(item.id) && !needsYou(item.state)) item,
    ];
    return [
      if (waiting.isNotEmpty) ...[
        const SectionLabel('Needs you'),
        for (final (index, item) in waiting.indexed)
          SessionTile(_link, item, first: index == 0),
      ],
      for (final (index, window) in _link.windows.indexed)
        _WindowCard(
          _link,
          window,
          sessions,
          label: _link.windows.length == 1 ? 'Window' : 'Window ${index + 1}',
        ),
      if (loose.isNotEmpty) ...[
        const SectionLabel('Not in a window'),
        for (final (index, item) in loose.indexed)
          SessionTile(_link, item, first: index == 0),
      ],
    ];
  }

  Widget _search() => Container(
    // Floors, here and on the entries below: large text makes them taller.
    constraints: const BoxConstraints(minHeight: 44),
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
            style: Face.title.copyWith(fontWeight: FontWeight.w400),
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
  );

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: _link,
    builder: (context, _) {
      final host = _link.host;
      final online = _link.online;
      final count = _link.sessions.length;
      final dialing = !online && (_link.busy || _link.retrying);
      final query = _filter.text.trim().toLowerCase();
      final pictured = query.isEmpty && _link.windows.isNotEmpty;
      // Each window draws one tab of one workspace, so those are the only
      // screens to keep fresh.
      _link.want(this, {
        if (pictured)
          for (final window in _link.windows)
            for (final pane in shownPanes(
              window,
              _link.shownWorkspaces,
              _link.shownTabs,
            ))
              pane.sessionId,
      });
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
                      _search(),
                      if (pictured)
                        ..._windows({
                          for (final item in _link.sessions) item.id: item,
                        })
                      else
                        ..._list(query),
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

/// What a window holds, in words.
String windowSummary(WindowView window, Map<String, SessionRow> sessions) {
  final tabs = window.workspaces.fold(0, (sum, item) => sum + item.tabs.length);
  final waiting = panesOf(window)
      .where((pane) => needsYou(sessions[pane.sessionId]?.state))
      .length;
  return [
    tabs == 1 ? '1 tab' : '$tabs tabs',
    if (waiting == 1) '1 needs you' else if (waiting > 1) '$waiting need you',
  ].join(' · ');
}

class _WindowCard extends StatelessWidget {
  const _WindowCard(
    this.connection,
    this.window,
    this.sessions, {
    required this.label,
  });
  final Connection connection;
  final WindowView window;
  final Map<String, SessionRow> sessions;
  final String label;

  void _open(String sessionId) {
    final item = sessions[sessionId];
    if (item != null && !connection.busy) connection.open(item);
  }

  @override
  Widget build(BuildContext context) {
    final waiting = panesOf(window)
        .any((pane) => needsYou(sessions[pane.sessionId]?.state));
    final shown = shownWorkspace(window, connection.shownWorkspaces);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        SectionLabel(
          label,
          trailing: Padding(
            padding: const EdgeInsets.only(right: 12),
            child: Text(
              windowSummary(window, sessions),
              style: Face.tag.copyWith(
                color: waiting ? Shade.attention : Shade.quiet,
              ),
            ),
          ),
        ),
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 4, 16, 10),
          child: Wrap(
            spacing: 8,
            runSpacing: 8,
            children: [
              for (final workspace in window.workspaces)
                WorkspaceEntry(
                  key: ValueKey('workspace-${workspace.id}'),
                  workspace: workspace,
                  sessions: sessions,
                  selected: workspace.id == shown?.id,
                  onTap: () =>
                      connection.showWorkspace(window.id, workspace.id),
                ),
            ],
          ),
        ),
        if (shown != null)
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 12),
            child: LayoutBuilder(
              builder: (context, box) => SizedBox(
                height: WorkspaceMap.heightFor(
                  shown,
                  window.aspect,
                  box.maxWidth,
                ),
                child: WorkspaceMap(
                  workspace: shown,
                  sessions: sessions,
                  previews: connection.previews,
                  repaint: connection.previewsChanged,
                  shownTabs: connection.shownTabs,
                  onTab: (tab) => connection.showTab(shown.id, tab),
                  onPane: _open,
                ),
              ),
            ),
          ),
        const SizedBox(height: 8),
      ],
    );
  }
}

/// One workspace of a window as a row of its own: its colour and name, how
/// many tabs it holds, and its most urgent agent state. The chosen one is
/// outlined in the workspace's colour.
class WorkspaceEntry extends StatelessWidget {
  const WorkspaceEntry({
    super.key,
    required this.workspace,
    required this.sessions,
    required this.selected,
    required this.onTap,
  });
  final WorkspaceView workspace;
  final Map<String, SessionRow> sessions;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final accent = workspace.accent == null
        ? Shade.quiet
        : Color(workspace.accent!);
    final title = workspaceTitle(workspace, sessions);
    final state = workspaceState(workspace, sessions);
    final mark = agentState(state);
    final tabs = workspace.tabs.length;
    return Semantics(
      button: true,
      selected: selected,
      label: [
        'Workspace $title',
        tabs == 1 ? '1 tab' : '$tabs tabs',
        ?mark?.label,
      ].join(', '),
      onTap: onTap,
      excludeSemantics: true,
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(4),
        child: Container(
          constraints: const BoxConstraints(
            minHeight: 44,
            minWidth: 64,
            maxWidth: 220,
          ),
          padding: const EdgeInsets.symmetric(horizontal: 12),
          decoration: BoxDecoration(
            color: selected ? Shade.windowGround : null,
            border: Border.all(
              color: selected ? accent : Shade.edge,
              width: selected ? 1.5 : 1,
            ),
            borderRadius: BorderRadius.circular(4),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Container(width: 6, height: 6, color: accent),
              const SizedBox(width: 8),
              Flexible(
                child: Text(
                  title,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: Face.title.copyWith(
                    fontSize: 14,
                    color: selected ? Shade.text : Shade.dim,
                  ),
                ),
              ),
              const SizedBox(width: 8),
              Text('$tabs', style: Face.data),
              if (mark != null && mark.tone != Tone.quiet) ...[
                const SizedBox(width: 8),
                StatusDot(
                  toneColor(mark.tone),
                  pulse: state == AgentState.processing,
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}
