import 'dart:math' as math;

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
              constraints: const BoxConstraints(maxWidth: 150),
              child: StateMark(
                state.label,
                state.tone,
                pulse: item.state == 'Processing',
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

/// How tall a window's picture is at [width]. Very wide and very tall
/// windows are pulled toward a shape a phone can show usefully.
double mapHeight(WindowView window, double width, {double extra = 0}) =>
    width / window.aspect.clamp(1.15, 2.3) + extra;

/// One computer's windows, drawn as the computer lays them out, under the
/// sessions that are waiting on a person. Typing in the search field turns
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
      SectionLabel(_link.windows.length == 1 ? 'Window' : 'Windows'),
      for (final window in _link.windows) _WindowCard(_link, window, sessions),
      if (loose.isNotEmpty) ...[
        const SectionLabel('Not in a window'),
        for (final (index, item) in loose.indexed)
          SessionTile(_link, item, first: index == 0),
      ],
    ];
  }

  Widget _search() => Container(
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
      // The pictures show each window's active tab, so those are the
      // screens to keep fresh.
      _link.want(this, {
        if (pictured)
          for (final window in _link.windows)
            for (final workspace in window.workspaces)
              if (workspace.tabs.isNotEmpty)
                for (final pane
                    in workspace
                        .tabs[WindowMap.shownTab(workspace, const {})]
                        .panes)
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

/// What a window holds, in words: for the card's corner and for a screen
/// reader, which cannot see the picture.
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
  const _WindowCard(this.connection, this.window, this.sessions);
  final Connection connection;
  final WindowView window;
  final Map<String, SessionRow> sessions;

  @override
  Widget build(BuildContext context) {
    final title = windowTitle(window, sessions);
    final summary = windowSummary(window, sessions);
    final waiting = panesOf(window)
        .any((pane) => needsYou(sessions[pane.sessionId]?.state));
    return Semantics(
      button: true,
      label: 'Window $title, $summary',
      onTap: () => connection.showWindow(window.id),
      excludeSemantics: true,
      child: InkWell(
        key: ValueKey('window-${window.id}'),
        onTap: () => connection.showWindow(window.id),
        child: Padding(
          padding: const EdgeInsets.fromLTRB(20, 8, 20, 16),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  Expanded(
                    child: Text(
                      title,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: Face.title,
                    ),
                  ),
                  const SizedBox(width: 12),
                  Text(
                    summary,
                    style: Face.tag.copyWith(
                      color: waiting ? Shade.attention : Shade.quiet,
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 10),
              LayoutBuilder(
                builder: (context, box) => SizedBox(
                  height: mapHeight(window, box.maxWidth),
                  child: WindowMap(
                    window: window,
                    sessions: sessions,
                    previews: connection.previews,
                    repaint: connection.previewsChanged,
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// One window, as large as the phone allows: switch between each
/// workspace's tabs, then open a pane. Switching tabs here changes only what
/// the phone shows, never the computer.
class WindowScreen extends StatefulWidget {
  const WindowScreen(this.connection, {super.key});
  final Connection connection;

  @override
  State<WindowScreen> createState() => _WindowScreenState();
}

class _WindowScreenState extends State<WindowScreen> {
  // The tab chosen here for each workspace; the host's own until one is.
  final _tabs = <String, int>{};
  Connection get _link => widget.connection;

  @override
  void dispose() {
    _link.want(this, const {});
    super.dispose();
  }

  void _open(String sessionId) {
    final matches = _link.sessions.where((item) => item.id == sessionId);
    if (matches.isNotEmpty && !_link.busy) _link.open(matches.first);
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: _link,
    builder: (context, _) {
      final sessions = {for (final item in _link.sessions) item.id: item};
      final found = _link.windows.where((item) => item.id == _link.window);
      final window = found.isEmpty ? null : found.first;
      final shown = <(WorkspaceView, TabView)>[
        if (window != null)
          for (final workspace in window.workspaces)
            if (workspace.tabs.isNotEmpty)
              (workspace, workspace.tabs[WindowMap.shownTab(workspace, _tabs)]),
      ];
      _link.want(this, {
        for (final (_, tab) in shown)
          for (final pane in tab.panes) pane.sessionId,
      });
      return Scaffold(
        body: SafeArea(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              ScreenHeader(
                title: window == null ? '' : windowTitle(window, sessions),
                onBack: () => _link.showWindow(null),
                detail: DataText(
                  [
                    _link.host?.label ?? '',
                    if (window != null) windowSummary(window, sessions),
                  ].join(' · '),
                ),
              ),
              Activity(_link.busy),
              if (_link.error != null)
                Notice(
                  _link.error!,
                  action: 'Dismiss',
                  onAction: () => _link.report(null),
                ),
              if (window != null)
                Expanded(
                  child: ListView(
                    padding: const EdgeInsets.only(bottom: 24),
                    children: [
                      Padding(
                        padding: const EdgeInsets.fromLTRB(12, 12, 12, 0),
                        child: LayoutBuilder(
                          builder: (context, box) => SizedBox(
                            // Room for the tab strips, and never so short
                            // that a pane is hard to hit.
                            height: math.max(
                              300,
                              mapHeight(window, box.maxWidth, extra: 44),
                            ),
                            child: WindowMap(
                              window: window,
                              sessions: sessions,
                              previews: _link.previews,
                              repaint: _link.previewsChanged,
                              selectedTabs: _tabs,
                              onTab: (workspace, tab) =>
                                  setState(() => _tabs[workspace.id] = tab),
                              onPane: _open,
                            ),
                          ),
                        ),
                      ),
                      // The same panes as rows: full-size targets, and the
                      // way in for anyone who cannot use the picture.
                      for (final (workspace, tab) in shown) ...[
                        SectionLabel(
                          [
                            ?workspace.name,
                            tabTitle(tab, sessions),
                          ].join(' · '),
                        ),
                        for (final (index, pane) in tab.panes.indexed)
                          if (sessions[pane.sessionId] case final item?)
                            SessionTile(_link, item, first: index == 0),
                      ],
                    ],
                  ),
                ),
            ],
          ),
        ),
      );
    },
  );
}
