import 'dart:math' as math;

import 'package:flutter/material.dart';

import 'src/rust/api/simple.dart';
import 'terminal_view.dart';
import 'theme.dart';
import 'widgets.dart';

/// What a window is called on the phone: its workspaces' names, or failing
/// that the title of its first session.
String windowTitle(WindowView window, Map<String, SessionRow> sessions) {
  final names = <String>[];
  for (final workspace in window.workspaces) {
    final name = workspace.name;
    if (name != null && name.isNotEmpty && !names.contains(name)) {
      names.add(name);
    }
  }
  if (names.isNotEmpty) return names.join(' · ');
  for (final workspace in window.workspaces) {
    for (final tab in workspace.tabs) {
      for (final pane in tab.panes) {
        final title = sessions[pane.sessionId]?.title;
        if (title != null) return title;
      }
    }
  }
  return 'Window';
}

/// A tab is named for its first pane, with a count when it holds more.
String tabTitle(TabView tab, Map<String, SessionRow> sessions) {
  final first = tab.panes.isEmpty ? null : sessions[tab.panes.first.sessionId];
  final title = first?.title ?? 'Session';
  return tab.panes.length > 1 ? '$title +${tab.panes.length - 1}' : title;
}

/// The most urgent agent state among [panes]: attention, then working.
String? tabState(TabView tab, Map<String, SessionRow> sessions) {
  String? working;
  for (final pane in tab.panes) {
    final state = sessions[pane.sessionId]?.state;
    if (needsYou(state)) return state;
    if (state == 'Processing') working = state;
  }
  return working;
}

/// One host window drawn as the host lays it out: workspaces side by side,
/// a strip of tabs over each, and the chosen tab's panes showing what is on
/// their screens.
///
/// Compact, it is a picture for a list and takes no touches of its own.
/// Detailed, tabs switch what is shown here (never on the host) and a pane
/// opens its session.
class WindowMap extends StatelessWidget {
  const WindowMap({
    super.key,
    required this.window,
    required this.sessions,
    required this.previews,
    required this.repaint,
    this.selectedTabs = const {},
    this.onTab,
    this.onPane,
  });
  final WindowView window;
  final Map<String, SessionRow> sessions;
  final Map<String, DisplayFrame> previews;

  /// Ticks when any preview changes.
  final Listenable repaint;

  /// The tab showing in each workspace, by workspace id; the host's own
  /// active tab where none is chosen.
  final Map<String, int> selectedTabs;
  final void Function(WorkspaceView workspace, int tab)? onTab;
  final ValueChanged<String>? onPane;

  bool get detailed => onPane != null;

  /// The tab of [workspace] this map shows.
  static int shownTab(WorkspaceView workspace, Map<String, int> selected) =>
      (selected[workspace.id] ?? workspace.activeTab).clamp(
        0,
        math.max(0, workspace.tabs.length - 1),
      );

  @override
  Widget build(BuildContext context) => DecoratedBox(
    decoration: BoxDecoration(
      // The gaps between workspaces and panes show this through as rules.
      color: const Color(0xff34363b),
      border: Border.all(color: Shade.edge),
      borderRadius: BorderRadius.circular(4),
    ),
    child: ClipRRect(
      borderRadius: BorderRadius.circular(3),
      child: LayoutBuilder(
        builder: (context, box) => Stack(
          children: [
            for (final workspace in window.workspaces)
              Positioned(
                left: workspace.left * box.maxWidth,
                top: workspace.top * box.maxHeight,
                width: workspace.width * box.maxWidth,
                height: workspace.height * box.maxHeight,
                child: Padding(
                  padding: EdgeInsets.only(
                    left: workspace.left > 0 ? 1 : 0,
                    top: workspace.top > 0 ? 1 : 0,
                  ),
                  child: _Workspace(this, workspace),
                ),
              ),
          ],
        ),
      ),
    ),
  );
}

class _Workspace extends StatelessWidget {
  const _Workspace(this.map, this.workspace);
  final WindowMap map;
  final WorkspaceView workspace;

  @override
  Widget build(BuildContext context) {
    final shown = WindowMap.shownTab(workspace, map.selectedTabs);
    final accent = workspace.accent == null
        ? Shade.quiet
        : Color(workspace.accent!);
    final panes = workspace.tabs.isEmpty
        ? const <PaneView>[]
        : workspace.tabs[shown].panes;
    return ColoredBox(
      color: Shade.ground,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (map.detailed)
            _TabStrip(map, workspace, shown, accent)
          else
            _TabTicks(workspace, shown, accent),
          Expanded(
            child: LayoutBuilder(
              builder: (context, box) => Stack(
                children: [
                  for (final pane in panes)
                    Positioned(
                      left: pane.left * box.maxWidth,
                      top: pane.top * box.maxHeight,
                      width: pane.width * box.maxWidth,
                      height: pane.height * box.maxHeight,
                      child: Padding(
                        padding: EdgeInsets.only(
                          left: pane.left > 0 ? 1 : 0,
                          top: pane.top > 0 ? 1 : 0,
                        ),
                        child: _Pane(map, pane),
                      ),
                    ),
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// The compact strip: the workspace's colour and name, and a tick per tab.
class _TabTicks extends StatelessWidget {
  const _TabTicks(this.workspace, this.shown, this.accent);
  final WorkspaceView workspace;
  final int shown;
  final Color accent;

  @override
  Widget build(BuildContext context) => Container(
    height: 18,
    padding: const EdgeInsets.symmetric(horizontal: 6),
    decoration: const BoxDecoration(
      border: Border(bottom: BorderSide(color: Shade.hairline)),
    ),
    child: Row(
      children: [
        Container(width: 5, height: 5, color: accent),
        const SizedBox(width: 5),
        Expanded(
          child: Text(
            workspace.name ?? '',
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            textScaler: TextScaler.noScaling,
            style: Face.tag.copyWith(fontSize: 10, height: 1.1),
          ),
        ),
        for (var index = 0; index < math.min(workspace.tabs.length, 8); index++)
          Container(
            width: 9,
            height: 2,
            margin: const EdgeInsets.only(left: 3),
            color: index == shown ? Shade.text : Shade.edge,
          ),
      ],
    ),
  );
}

/// The detailed strip: every tab by name, the shown one underlined in the
/// workspace's colour.
class _TabStrip extends StatelessWidget {
  const _TabStrip(this.map, this.workspace, this.shown, this.accent);
  final WindowMap map;
  final WorkspaceView workspace;
  final int shown;
  final Color accent;

  static const height = 44.0;

  @override
  Widget build(BuildContext context) => Container(
    height: height,
    decoration: const BoxDecoration(
      border: Border(bottom: BorderSide(color: Shade.hairline)),
    ),
    child: ListView(
      scrollDirection: Axis.horizontal,
      children: [
        for (final (index, tab) in workspace.tabs.indexed)
          _Tab(
            key: ValueKey('tab-${workspace.id}-$index'),
            title: tabTitle(tab, map.sessions),
            state: tabState(tab, map.sessions),
            selected: index == shown,
            accent: accent,
            onTap: () => map.onTab?.call(workspace, index),
          ),
      ],
    ),
  );
}

class _Tab extends StatelessWidget {
  const _Tab({
    super.key,
    required this.title,
    required this.state,
    required this.selected,
    required this.accent,
    required this.onTap,
  });
  final String title;
  final String? state;
  final bool selected;
  final Color accent;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final mark = agentState(state);
    return Semantics(
      button: true,
      selected: selected,
      label: mark == null ? 'Tab $title' : 'Tab $title, ${mark.label}',
      onTap: onTap,
      excludeSemantics: true,
      child: InkWell(
        onTap: onTap,
        child: Container(
          constraints: const BoxConstraints(minWidth: 48, maxWidth: 148),
          padding: const EdgeInsets.symmetric(horizontal: 12),
          decoration: BoxDecoration(
            border: Border(
              bottom: BorderSide(
                color: selected ? accent : Colors.transparent,
                width: 2,
              ),
            ),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (mark != null) ...[
                StatusDot(toneColor(mark.tone), pulse: state == 'Processing'),
                const SizedBox(width: 6),
              ],
              Flexible(
                child: Text(
                  title,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: Face.tag.copyWith(
                    color: selected ? Shade.text : Shade.quiet,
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

class _Pane extends StatelessWidget {
  const _Pane(this.map, this.pane);
  final WindowMap map;
  final PaneView pane;

  @override
  Widget build(BuildContext context) {
    final session = map.sessions[pane.sessionId];
    final mark = agentState(session?.state);
    final waiting = needsYou(session?.state);
    final picture = Stack(
      fit: StackFit.expand,
      children: [
        RepaintBoundary(
          child: ListenableBuilder(
            listenable: map.repaint,
            builder: (context, _) => CustomPaint(
              painter: PreviewPainter(map.previews[pane.sessionId]),
            ),
          ),
        ),
        // A waiting pane is ringed, so it is found without reading labels.
        if (waiting)
          DecoratedBox(
            decoration: BoxDecoration(
              border: Border.all(
                color: toneColor(mark!.tone),
                width: map.detailed ? 1.5 : 1,
              ),
            ),
          ),
        if (map.detailed)
          Align(
            alignment: Alignment.bottomLeft,
            child: Container(
              margin: const EdgeInsets.all(4),
              padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 3),
              color: const Color(0xe617181c),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  if (mark != null) ...[
                    StatusDot(
                      toneColor(mark.tone),
                      pulse: session?.state == 'Processing',
                    ),
                    const SizedBox(width: 5),
                  ],
                  Flexible(
                    child: Text(
                      session?.title ?? 'Session',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: Face.tag.copyWith(fontSize: 11, color: Shade.text),
                    ),
                  ),
                ],
              ),
            ),
          )
        else if (mark != null && mark.tone != Tone.quiet)
          Align(
            alignment: Alignment.topRight,
            child: Padding(
              padding: const EdgeInsets.all(4),
              child: StatusDot(
                toneColor(mark.tone),
                pulse: session?.state == 'Processing',
              ),
            ),
          ),
      ],
    );
    if (!map.detailed) return picture;
    return Semantics(
      button: true,
      label: ['Open ${session?.title ?? 'session'}', ?mark?.label].join(', '),
      onTap: () => map.onPane?.call(pane.sessionId),
      excludeSemantics: true,
      child: InkWell(
        key: ValueKey('pane-${pane.sessionId}'),
        onTap: () => map.onPane?.call(pane.sessionId),
        child: picture,
      ),
    );
  }
}

/// A session's screen scaled into whatever box it is given. Where a cell is
/// wide enough the real characters are drawn; below that each run of text
/// becomes a bar in its own colour, which keeps the screen's shape.
class PreviewPainter extends CustomPainter {
  PreviewPainter(this.frame);
  final DisplayFrame? frame;

  static final _advance = SessionViewport.cellFor(100).width / 100;
  static const _ground = 0xff101216;

  @override
  void paint(Canvas canvas, Size size) {
    final frame = this.frame;
    if (frame == null || frame.columns == 0 || frame.rows == 0) return;
    canvas.clipRect(Offset.zero & size);
    final cellWidth = size.width / frame.columns;
    final cellHeight = size.height / frame.rows;
    final fill = Paint();
    final legible = cellWidth >= 2.2;
    final style = TextStyle(
      fontFamily: monoFont,
      fontSize: cellWidth / _advance,
      height: cellHeight * _advance / cellWidth,
      fontFeatures: const [
        FontFeature.disable('liga'),
        FontFeature.disable('calt'),
      ],
    );
    for (var row = 0; row < frame.rows; row++) {
      final first = row * frame.columns;
      final top = row * cellHeight;
      // Coloured backgrounds, one rectangle per run.
      for (var start = 0; start < frame.columns;) {
        final color = frame.background[first + start];
        var end = start + 1;
        while (end < frame.columns && frame.background[first + end] == color) {
          end++;
        }
        if (color != _ground) {
          canvas.drawRect(
            Rect.fromLTWH(
              start * cellWidth,
              top,
              (end - start) * cellWidth,
              cellHeight + .5,
            ),
            fill..color = Color(color),
          );
        }
        start = end;
      }
      bool blank(int column) {
        final index = first + column;
        return frame.text[index] == ' ' ||
            frame.styles[index] & 128 != 0 ||
            frame.text[index].startsWith('\u{10eeee}');
      }

      for (var start = 0; start < frame.columns;) {
        if (blank(start)) {
          start++;
          continue;
        }
        final color = frame.foreground[first + start];
        var end = start + 1;
        // Text keeps its spaces inside a run; bars break at every space.
        while (end < frame.columns &&
            frame.foreground[first + end] == color &&
            (legible
                ? !(blank(end) && (end + 1 >= frame.columns || blank(end + 1)))
                : !blank(end))) {
          end++;
        }
        if (legible) {
          final text = TextPainter(
            text: TextSpan(
              text: [
                for (var column = start; column < end; column++)
                  // The second half of a wide character has no text of its own.
                  if (frame.styles[first + column] & 128 == 0)
                    frame.text[first + column],
              ].join(),
              style: style.copyWith(color: Color(color)),
            ),
            textDirection: TextDirection.ltr,
            maxLines: 1,
          )..layout();
          text.paint(canvas, Offset(start * cellWidth, top));
          text.dispose();
        } else {
          canvas.drawRect(
            Rect.fromLTWH(
              start * cellWidth,
              top + cellHeight * .22,
              (end - start) * cellWidth,
              math.max(.8, cellHeight * .56),
            ),
            fill..color = Color(color).withValues(alpha: .7),
          );
        }
        start = end;
      }
    }
  }

  @override
  bool shouldRepaint(covariant PreviewPainter oldDelegate) =>
      !identical(oldDelegate.frame, frame);
}
