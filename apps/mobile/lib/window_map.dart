import 'dart:math' as math;

import 'package:flutter/material.dart';

import 'cells.dart';
import 'src/rust/api/simple.dart';
import 'terminal_view.dart';
import 'theme.dart';
import 'widgets.dart';

/// What a workspace is called on the phone: its name, or failing that the
/// title of its first tab.
String workspaceTitle(
  WorkspaceView workspace,
  Map<String, SessionRow> sessions,
) {
  final name = workspace.name;
  if (name != null && name.isNotEmpty) return name;
  return workspace.tabs.isEmpty
      ? 'Workspace'
      : tabTitle(workspace.tabs.first, sessions);
}

/// The most urgent agent state anywhere in [workspace].
AgentState? workspaceState(
  WorkspaceView workspace,
  Map<String, SessionRow> sessions,
) {
  AgentState? working;
  for (final tab in workspace.tabs) {
    final state = tabState(tab, sessions);
    if (needsYou(state)) return state;
    working ??= state;
  }
  return working;
}

/// A tab is named for its first pane, with a count when it holds more.
String tabTitle(TabView tab, Map<String, SessionRow> sessions) {
  final first = tab.panes.isEmpty ? null : sessions[tab.panes.first.sessionId];
  final title = first?.title ?? 'Session';
  return tab.panes.length > 1 ? '$title +${tab.panes.length - 1}' : title;
}

/// The most urgent agent state among [panes]: attention, then working.
AgentState? tabState(TabView tab, Map<String, SessionRow> sessions) {
  AgentState? working;
  for (final pane in tab.panes) {
    final state = sessions[pane.sessionId]?.state;
    if (needsYou(state)) return state;
    if (state == AgentState.processing) working = state;
  }
  return working;
}

/// One workspace drawn the way the desktop draws it: on a lighter ground,
/// its bar of tabs over the pane cards of the tab that is showing, whose tab
/// card opens into them. Each pane shows what is on its session's screen.
///
/// A tab switches what is shown here, never on the host; a pane opens its
/// session.
class WorkspaceMap extends StatelessWidget {
  const WorkspaceMap({
    super.key,
    required this.workspace,
    required this.sessions,
    required this.previews,
    required this.repaint,
    required this.shownTabs,
    required this.onTab,
    required this.onPane,
  });
  final WorkspaceView workspace;
  final Map<String, SessionRow> sessions;
  final Map<String, DisplayFrame> previews;

  /// Ticks when any preview changes.
  final Listenable repaint;

  /// The tab showing in each workspace, by workspace id; the host's own
  /// active tab where none is chosen.
  final Map<String, int> shownTabs;
  final ValueChanged<int> onTab;
  final ValueChanged<String> onPane;

  static const barHeight = 40.0;
  static const _margin = 4.0;

  /// The tab of [workspace] a map shows.
  static int shownTab(WorkspaceView workspace, Map<String, int> shown) =>
      (shown[workspace.id] ?? workspace.activeTab).clamp(
        0,
        math.max(0, workspace.tabs.length - 1),
      );

  /// How tall to draw [workspace] at [width]: its own proportions within a
  /// window of [aspect], pulled toward a shape a phone shows usefully.
  static double heightFor(
    WorkspaceView workspace,
    double aspect,
    double width,
  ) {
    final own = aspect * workspace.width / math.max(workspace.height, .01);
    return barHeight + width / own.clamp(1.2, 2.2);
  }

  @override
  Widget build(BuildContext context) {
    final shown = shownTab(workspace, shownTabs);
    final panes = workspace.tabs.isEmpty
        ? const <PaneView>[]
        : workspace.tabs[shown].panes;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: Shade.windowGround,
        border: Border.all(color: Shade.edge),
        borderRadius: BorderRadius.circular(6),
      ),
      child: ClipRRect(
        borderRadius: BorderRadius.circular(5),
        child: Stack(
          children: [
            Positioned.fill(
              top: barHeight,
              child: Padding(
                padding: const EdgeInsets.fromLTRB(
                  _margin,
                  0,
                  _margin,
                  _margin,
                ),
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
                              left: pane.left > 0 ? _margin : 0,
                              top: pane.top > 0 ? _margin : 0,
                            ),
                            // A lone pane is already named by its tab.
                            child: _Pane(this, pane, named: panes.length > 1),
                          ),
                        ),
                    ],
                  ),
                ),
              ),
            ),
            // Painted after the panes and one pixel taller than the bar, so
            // the open tab's card covers the pane's top edge and the two
            // read as one outlined surface.
            Positioned(
              left: 0,
              right: 0,
              top: 0,
              height: barHeight + 1,
              child: _TabBar(this, shown),
            ),
          ],
        ),
      ),
    );
  }
}

/// A workspace's tabs as the desktop lays them out: dividing the bar between
/// them, each up to a maximum width. Tabs that cannot all fit at a width a
/// finger can hit scroll sideways.
class _TabBar extends StatelessWidget {
  const _TabBar(this.map, this.shown);
  final WorkspaceMap map;
  final int shown;

  static const _minTab = 104.0, _maxTab = 200.0, _inset = 6.0;

  @override
  Widget build(BuildContext context) {
    final workspace = map.workspace;
    final accent = workspace.accent == null
        ? Shade.quiet
        : Color(workspace.accent!);
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: _inset),
      child: LayoutBuilder(
        builder: (context, box) {
          final count = math.max(1, workspace.tabs.length);
          final width = (box.maxWidth / count).clamp(_minTab, _maxTab);
          final tabs = [
            for (final (index, tab) in workspace.tabs.indexed)
              _Tab(
                key: ValueKey('tab-${workspace.id}-$index'),
                width: width,
                title: tabTitle(tab, map.sessions),
                state: tabState(tab, map.sessions),
                shown: index == shown,
                // A mark separates two resting tabs, never a card.
                divided:
                    index != shown &&
                    index + 1 != shown &&
                    index + 1 < workspace.tabs.length,
                accent: accent,
                onTap: () => map.onTab(index),
              ),
          ];
          return width * count > box.maxWidth + .5
              ? ListView(scrollDirection: Axis.horizontal, children: tabs)
              : Row(children: tabs);
        },
      ),
    );
  }
}

class _Tab extends StatelessWidget {
  const _Tab({
    super.key,
    required this.width,
    required this.title,
    required this.state,
    required this.shown,
    required this.divided,
    required this.accent,
    required this.onTap,
  });
  final double width;
  final String title;
  final AgentState? state;
  final bool shown;
  final bool divided;
  final Color accent;
  final VoidCallback onTap;

  /// The strip shows above a card's rounded top, as on the desktop.
  static const _topGap = 5.0;

  @override
  Widget build(BuildContext context) {
    final mark = agentState(state);
    return Semantics(
      button: true,
      selected: shown,
      label: mark == null ? 'Tab $title' : 'Tab $title, ${mark.label}',
      onTap: onTap,
      excludeSemantics: true,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: onTap,
        child: SizedBox(
          width: width,
          child: Stack(
            children: [
              if (shown)
                Positioned.fill(
                  top: _topGap,
                  child: CustomPaint(painter: _TabCardPainter(accent)),
                ),
              Positioned.fill(
                top: _topGap,
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 8),
                  child: Row(
                    children: [
                      if (mark != null) ...[
                        StatusDot(
                          toneColor(mark.tone),
                          pulse: state == AgentState.processing,
                        ),
                        const SizedBox(width: 5),
                      ],
                      Expanded(
                        child: Text(
                          title,
                          maxLines: 1,
                          softWrap: false,
                          overflow: TextOverflow.fade,
                          textScaler: TextScaler.noScaling,
                          style: Face.tag.copyWith(
                            fontSize: 12,
                            color: shown ? Shade.text : Shade.quiet,
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
              if (divided)
                const Positioned(
                  right: 0,
                  top: 17,
                  width: 1,
                  height: 12,
                  child: ColoredBox(color: Shade.edge),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// The open tab's card: pane fill under rounded top corners, outlined on
/// its top and sides only so it runs into the pane below, with the
/// workspace's colour as a tick along its top edge.
class _TabCardPainter extends CustomPainter {
  _TabCardPainter(this.accent);
  final Color accent;

  @override
  void paint(Canvas canvas, Size size) {
    const radius = Radius.circular(5);
    canvas.drawRRect(
      RRect.fromRectAndCorners(
        Offset.zero & size,
        topLeft: radius,
        topRight: radius,
      ),
      Paint()..color = Shade.pane,
    );
    canvas.drawPath(
      Path()
        ..moveTo(.5, size.height)
        ..lineTo(.5, 5)
        ..arcToPoint(const Offset(5, .5), radius: radius)
        ..lineTo(size.width - 5, .5)
        ..arcToPoint(Offset(size.width - .5, 5), radius: radius)
        ..lineTo(size.width - .5, size.height),
      Paint()
        ..color = _paneEdge
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1,
    );
    canvas.drawRect(
      Rect.fromLTWH(8, 0, math.max(0, size.width - 16), 2),
      Paint()..color = accent,
    );
  }

  @override
  bool shouldRepaint(covariant _TabCardPainter oldDelegate) =>
      oldDelegate.accent != accent;
}

/// The outline a pane card and its open tab share.
const _paneEdge = Color(0xff34363b);

class _Pane extends StatelessWidget {
  const _Pane(this.map, this.pane, {required this.named});
  final WorkspaceMap map;
  final PaneView pane;
  final bool named;

  @override
  Widget build(BuildContext context) {
    final session = map.sessions[pane.sessionId];
    final mark = agentState(session?.state);
    final waiting = needsYou(session?.state);
    void open() => map.onPane(pane.sessionId);
    return Semantics(
      button: true,
      label: ['Open ${session?.title ?? 'session'}', ?mark?.label].join(', '),
      onTap: open,
      excludeSemantics: true,
      child: GestureDetector(
        key: ValueKey('pane-${pane.sessionId}'),
        behavior: HitTestBehavior.opaque,
        onTap: open,
        child: DecoratedBox(
          // A waiting pane is ringed, so it is found without reading labels.
          decoration: BoxDecoration(
            color: Shade.pane,
            border: Border.all(
              color: waiting ? toneColor(mark!.tone) : _paneEdge,
              width: waiting ? 1.5 : 1,
            ),
            borderRadius: BorderRadius.circular(5),
          ),
          child: ClipRRect(
            borderRadius: BorderRadius.circular(4),
            child: LayoutBuilder(
              builder: (context, box) => Stack(
                fit: StackFit.expand,
                children: [
                  Padding(
                    padding: const EdgeInsets.all(3),
                    child: RepaintBoundary(
                      child: ListenableBuilder(
                        listenable: map.repaint,
                        builder: (context, _) => CustomPaint(
                          painter: PreviewPainter(map.previews[pane.sessionId]),
                        ),
                      ),
                    ),
                  ),
                  // Named where there is room; a small pane keeps its dot.
                  if (!named)
                    const SizedBox.shrink()
                  else if (box.maxWidth >= 96 && box.maxHeight >= 48)
                    Align(
                      alignment: Alignment.bottomLeft,
                      child: Container(
                        margin: const EdgeInsets.all(4),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 6,
                          vertical: 3,
                        ),
                        color: const Color(0xe617181c),
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            if (mark != null) ...[
                              StatusDot(
                                toneColor(mark.tone),
                                pulse: session?.state == AgentState.processing,
                              ),
                              const SizedBox(width: 5),
                            ],
                            Flexible(
                              child: Text(
                                session?.title ?? 'Session',
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                textScaler: TextScaler.noScaling,
                                style: Face.tag.copyWith(
                                  fontSize: 11,
                                  color: Shade.text,
                                ),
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
                          pulse: session?.state == AgentState.processing,
                        ),
                      ),
                    ),
                ],
              ),
            ),
          ),
        ),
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
        if (color != Cells.ground) {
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
            frame.styles[index] & Cells.wideSpacer != 0 ||
            Cells.isPlaceholder(frame.text[index]);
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
                  if (frame.styles[first + column] & Cells.wideSpacer == 0)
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
