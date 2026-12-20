import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'cells.dart';
import 'src/rust/api/simple.dart';
import 'theme.dart';

/// Decoded canonical images for the current scene revision. Images arrive
/// as they are first painted; a new revision disposes every earlier one.
/// Nothing is written to disk.
class SceneImages {
  BigInt? revision;
  final Map<String, ui.Image> _images = {};
  bool _disposed = false;

  List<String> get keys => _images.keys.toList();

  /// Decode the images a scene carries. The bridge sends only the ones this
  /// holder reported missing. Earlier textures stay paintable until the new
  /// ones are ready, so a revision change never blanks the images.
  Future<void> add(DisplayScene scene) async {
    final decoded = <String, ui.Image>{};
    for (final image in scene.images) {
      final completer = Completer<ui.Image>();
      ui.decodeImageFromPixels(
        image.rgba,
        image.width,
        image.height,
        ui.PixelFormat.rgba8888,
        completer.complete,
      );
      decoded[image.key] = await completer.future;
    }
    if (_disposed) {
      for (final image in decoded.values) {
        image.dispose();
      }
      return;
    }
    if (revision != scene.revision) {
      _clear();
      revision = scene.revision;
    }
    for (final entry in decoded.entries) {
      _images.remove(entry.key)?.dispose();
      _images[entry.key] = entry.value;
    }
  }

  ui.Image? operator [](String key) => _images[key];

  void _clear() {
    for (final image in _images.values) {
      image.dispose();
    }
    _images.clear();
  }

  void dispose() {
    _disposed = true;
    _clear();
  }
}

/// Laid-out text reused across frames, most recently used last. Scrolling
/// lays out only the line that entered and typing only the run that changed.
final _layouts = <(String, int, int, double?), TextPainter>{};

TextPainter _layout(String text, int color, int face, TextStyle style) {
  final key = (text, color, face, style.fontSize);
  final cached = _layouts.remove(key);
  if (cached != null) return _layouts[key] = cached;
  final painter = TextPainter(
    text: TextSpan(
      text: text,
      style: style.copyWith(
        color: Color(color),
        fontWeight: face & Cells.bold != 0
            ? FontWeight.bold
            : FontWeight.normal,
        fontStyle: face & Cells.italic != 0
            ? FontStyle.italic
            : FontStyle.normal,
        // A run must look exactly like its cells painted one by one.
        fontFeatures: const [
          FontFeature.disable('liga'),
          FontFeature.disable('calt'),
          FontFeature.disable('kern'),
        ],
      ),
    ),
    textDirection: TextDirection.ltr,
  )..layout();
  if (_layouts.length >= 1024) _layouts.remove(_layouts.keys.first)?.dispose();
  return _layouts[key] = painter;
}

/// Drop every retained layout, and with it the terminal text they hold.
void forgetLayouts() {
  for (final painter in _layouts.values) {
    painter.dispose();
  }
  _layouts.clear();
}

/// The frame's text as plain lines, for copying and for screen readers.
String transcriptOf(DisplayFrame frame) => List.generate(
  frame.rows,
  (row) => List.generate(frame.columns, (column) {
    final index = row * frame.columns + column;
    if (frame.styles[index] & Cells.wideSpacer != 0) return '';
    final glyph = frame.text[index];
    return Cells.isPlaceholder(glyph) ? ' ' : glyph;
  }).join().trimRight(),
).join('\n');

/// The terminal surface and its touch handling. Dragging pans a wide screen
/// and walks back through history, pinching changes the local text size.
/// Only explicit application scrolling sends wheel input to the host.
class SessionViewport extends StatefulWidget {
  const SessionViewport({
    super.key,
    required this.frame,
    required this.fontSize,
    this.images,
    this.controlling = false,
    this.offset = 0,
    this.onHistory,
    this.onWheel,
    this.onFontSize,
    this.onTap,
    this.onLongPress,
  });
  final DisplayFrame frame;
  final double fontSize;
  final SceneImages? images;

  /// A solid cursor marks a session this phone is typing into.
  final bool controlling;

  /// History rows the owner last asked the host for.
  final int offset;
  final ValueChanged<int>? onHistory;
  final void Function(int column, int row, bool up)? onWheel;
  final ValueChanged<double>? onFontSize;
  final VoidCallback? onTap;
  final VoidCallback? onLongPress;

  static const minFontSize = 5.0, maxFontSize = 28.0;

  String get transcript => transcriptOf(frame);

  /// The monospace cell box for one font size; shared with fit-to-phone sizing.
  static TextStyle styleFor(double fontSize) =>
      TextStyle(fontFamily: 'JetBrainsMono', fontSize: fontSize, height: 1.25);

  static Size cellFor(double fontSize) {
    final measure = TextPainter(
      text: TextSpan(text: 'M', style: styleFor(fontSize)),
      textDirection: TextDirection.ltr,
    )..layout();
    final cell = Size(measure.width, measure.height.ceilToDouble());
    measure.dispose();
    return cell;
  }

  /// The largest text size that shows [columns] across [width].
  static double fitFontSize(int columns, double width) {
    final unit = cellFor(100).width / 100;
    final size = width / (columns * unit);
    return ((size * 10).floor() / 10).clamp(minFontSize, maxFontSize);
  }

  @override
  State<SessionViewport> createState() => _SessionViewportState();
}

class _SessionViewportState extends State<SessionViewport>
    with SingleTickerProviderStateMixin {
  late final _fling = AnimationController.unbounded(vsync: this)
    ..addListener(_flingTick);
  Simulation? _flingX, _flingY;
  double _flungX = 0, _flungY = 0;
  Size _view = Size.zero;
  Size _cell = Size.zero;
  // Rows scrolled back from live: first within a screen taller than the
  // view, then into the host's history.
  int _scroll = 0;
  double? _anchor;
  double _dragY = 0;
  double _panX = 0;
  double _startSize = 0;
  bool _zooming = false;
  Axis? _axis;
  Offset _travel = Offset.zero;

  double get _gridWidth => widget.frame.columns * _cell.width;
  double get _gridHeight => widget.frame.rows * _cell.height;
  double get _maxPanX => math.max(0, _gridWidth - _view.width);

  /// Top of the live window in a screen taller than the view: the bottom of
  /// the screen, unless the cursor sits above that. While scrolled back it
  /// stays where scrolling began, so a history frame without a cursor does
  /// not shift the rows already on screen.
  double get _liveTop {
    final maxTop = math.max(0.0, _gridHeight - _view.height);
    if (_scroll > 0 && _anchor != null) return math.min(_anchor!, maxTop);
    final frame = widget.frame;
    if (!frame.cursorVisible || frame.cursorRow * _cell.height >= maxTop) {
      return maxTop;
    }
    return math.max(0, (frame.cursorRow + 1) * _cell.height - _view.height);
  }

  int get _localRows =>
      _cell.height == 0 ? 0 : (_liveTop / _cell.height).ceil();
  int get _maxScroll => _localRows + widget.frame.availableHistory;
  int get _history => math.max(0, _scroll - _localRows);
  double get _top => math.max(0, _liveTop - _scroll * _cell.height);

  @override
  void didUpdateWidget(SessionViewport old) {
    super.didUpdateWidget(old);
    // Typing or "Live" elsewhere moved the history position.
    if (widget.offset != old.offset && widget.offset != _history) {
      _scroll = widget.offset == 0 ? 0 : _localRows + widget.offset;
    }
    final frame = widget.frame;
    if (widget.controlling &&
        frame.cursorVisible &&
        frame.cursorColumn != old.frame.cursorColumn &&
        _cell.width > 0) {
      // Keep the cursor on screen while typing across a wide session.
      final left = frame.cursorColumn * _cell.width;
      if (left < _panX) {
        _panX = math.max(0, left - _cell.width * 4);
      } else if (left + _cell.width > _panX + _view.width) {
        _panX = math.min(_maxPanX, left + _cell.width * 5 - _view.width);
      }
    }
  }

  void _scrollBy(int rows) {
    if (_scroll == 0) _anchor = _liveTop;
    final next = (_scroll + rows).clamp(0, _maxScroll);
    if (next == _scroll) return;
    final before = _history;
    setState(() => _scroll = next);
    if (_history != before) widget.onHistory?.call(_history);
  }

  bool get _scrollApp =>
      widget.controlling && widget.frame.wheel && widget.onWheel != null;

  void _dragBy(Offset delta, {Offset? finger}) {
    if (_axis != Axis.vertical && delta.dx != 0) {
      final next = (_panX - delta.dx).clamp(0.0, _maxPanX);
      if (next != _panX) setState(() => _panX = next);
    }
    if (_axis != Axis.horizontal && _cell.height > 0) {
      _dragY += delta.dy;
      if (_scrollApp) {
        // One physical wheel notch typically moves several lines. Only a
        // finger on a painted cell may send it, never a fling or blank margin.
        if (finger == null || _dragY.abs() < 3 * _cell.height) return;
        final column = ((finger.dx + _panX) / _cell.width).floor();
        final row = ((finger.dy + _top) / _cell.height).floor();
        final up = _dragY > 0;
        _dragY = 0;
        if (_view.contains(finger) &&
            column < widget.frame.columns &&
            row < widget.frame.rows) {
          widget.onWheel!(column, row, up);
        }
        return;
      }
      final rows = (_dragY / _cell.height).truncate();
      if (rows != 0) {
        _dragY -= rows * _cell.height;
        _scrollBy(rows);
      }
    }
  }

  void _flingTick() {
    final seconds = _fling.lastElapsedDuration == null
        ? 0.0
        : _fling.lastElapsedDuration!.inMicroseconds / 1e6;
    final x = _flingX?.x(seconds) ?? 0, y = _flingY?.x(seconds) ?? 0;
    final step = Offset(x - _flungX, y - _flungY);
    _dragBy(step);
    _flungX = x;
    _flungY = y;
    // Momentum has nowhere to go once the edge it heads for is reached.
    if (step.dy > 0 && _scroll == _maxScroll ||
        step.dy < 0 && _scroll == 0 ||
        step.dx > 0 && _panX == 0 ||
        step.dx < 0 && _panX == _maxPanX) {
      _fling.stop();
    }
  }

  void _onScaleStart(ScaleStartDetails details) {
    _fling.stop();
    _startSize = widget.fontSize;
    _zooming = false;
    _axis = null;
    _travel = Offset.zero;
    _dragY = 0;
  }

  void _onScaleUpdate(ScaleUpdateDetails details) {
    if (details.pointerCount >= 2) {
      // A small dead zone keeps a clumsy two-finger touch from resizing text.
      if (!_zooming && (details.scale - 1).abs() < 0.08) return;
      _zooming = true;
      final size = ((_startSize * details.scale * 2).round() / 2).clamp(
        SessionViewport.minFontSize,
        SessionViewport.maxFontSize,
      );
      if (size != widget.fontSize) widget.onFontSize?.call(size);
      return;
    }
    if (_zooming) return;
    _travel += details.focalPointDelta;
    // Lock to the dominant direction so reading history never drifts sideways.
    _axis ??= _travel.distance < 8
        ? null
        : _travel.dx.abs() > _travel.dy.abs()
        ? Axis.horizontal
        : Axis.vertical;
    if (_axis != null) {
      _dragBy(details.focalPointDelta, finger: details.localFocalPoint);
    }
  }

  void _onScaleEnd(ScaleEndDetails details) {
    if (_zooming || _axis == null || (_scrollApp && _axis == Axis.vertical)) {
      return;
    }
    final velocity = details.velocity.pixelsPerSecond;
    final speed = _axis == Axis.vertical ? velocity.dy : velocity.dx;
    if (speed.abs() < 300 || MediaQuery.disableAnimationsOf(context)) return;
    _flungX = _flungY = 0;
    _flingX = _axis == Axis.horizontal
        ? ClampingScrollSimulation(position: 0, velocity: velocity.dx)
        : null;
    _flingY = _axis == Axis.vertical
        ? ClampingScrollSimulation(position: 0, velocity: velocity.dy)
        : null;
    _fling.animateWith(_flingX ?? _flingY!);
  }

  @override
  void dispose() {
    _fling.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final frame = widget.frame;
    final style = SessionViewport.styleFor(widget.fontSize);
    _cell = SessionViewport.cellFor(widget.fontSize);
    return LayoutBuilder(
      builder: (context, constraints) {
        _view = constraints.biggest;
        _panX = _panX.clamp(0.0, _maxPanX);
        _scroll = _scroll.clamp(0, _maxScroll);
        final back = _scroll > 0;
        return Stack(
          children: [
            Positioned.fill(
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: widget.onTap,
                onLongPress: widget.onLongPress,
                onScaleStart: _onScaleStart,
                onScaleUpdate: _onScaleUpdate,
                onScaleEnd: _onScaleEnd,
                child: Semantics(
                  label: 'Terminal viewport\n${widget.transcript}',
                  child: ExcludeSemantics(
                    child: ClipRect(
                      child: OverflowBox(
                        alignment: Alignment.topLeft,
                        minWidth: _gridWidth,
                        maxWidth: _gridWidth,
                        minHeight: _gridHeight,
                        maxHeight: _gridHeight,
                        child: Transform.translate(
                          offset: Offset(-_panX, -_top),
                          child: RepaintBoundary(
                            key: const ValueKey('terminal-pixels'),
                            child: CustomPaint(
                              size: Size(_gridWidth, _gridHeight),
                              painter: _FramePainter(
                                frame,
                                _cell,
                                style,
                                widget.images,
                                widget.controlling,
                              ),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
            // How much of a wide screen is showing, and where.
            if (_maxPanX > 0)
              Positioned(
                left: 8,
                right: 8,
                bottom: 2,
                height: 2,
                child: IgnorePointer(
                  child: CustomPaint(
                    painter: _PanPainter(
                      _panX / _gridWidth,
                      _view.width / _gridWidth,
                    ),
                  ),
                ),
              ),
            if (back)
              Positioned(
                right: 12,
                bottom: 12,
                child: _LivePill(
                  rows: _scroll,
                  onPressed: () {
                    _fling.stop();
                    _scrollBy(-_scroll);
                  },
                ),
              ),
          ],
        );
      },
    );
  }
}

class _PanPainter extends CustomPainter {
  _PanPainter(this.start, this.extent);
  final double start, extent;

  @override
  void paint(Canvas canvas, Size size) {
    canvas.drawRect(Offset.zero & size, Paint()..color = Shade.hairline);
    canvas.drawRect(
      Rect.fromLTWH(start * size.width, 0, extent * size.width, size.height),
      Paint()..color = Shade.quiet,
    );
  }

  @override
  bool shouldRepaint(covariant _PanPainter oldDelegate) =>
      oldDelegate.start != start || oldDelegate.extent != extent;
}

class _LivePill extends StatelessWidget {
  const _LivePill({required this.rows, required this.onPressed});
  final int rows;
  final VoidCallback onPressed;

  @override
  Widget build(BuildContext context) => Semantics(
    button: true,
    label: 'Return to live output, $rows rows back',
    excludeSemantics: true,
    child: GestureDetector(
      key: const ValueKey('to-live'),
      behavior: HitTestBehavior.opaque,
      onTap: onPressed,
      // The visible pill is smaller than its 48 dp touch area.
      child: Container(
        constraints: const BoxConstraints(minWidth: 48, minHeight: 48),
        alignment: Alignment.bottomRight,
        child: Container(
          height: 32,
          padding: const EdgeInsets.symmetric(horizontal: 10),
          decoration: BoxDecoration(
            color: Shade.raised,
            border: Border.all(color: Shade.edge),
            borderRadius: BorderRadius.circular(4),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              const GlyphIcon(Glyph.down, size: 14, color: Shade.text),
              const SizedBox(width: 6),
              Text('Live', style: Face.tag.copyWith(color: Shade.text)),
            ],
          ),
        ),
      ),
    ),
  );
}

/// The screen's text in a sheet where it can be selected and copied.
Future<void> showTranscript(BuildContext context, DisplayFrame frame) {
  final text = transcriptOf(frame);
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    useSafeArea: true,
    builder: (context) => SafeArea(
      child: SizedBox(
        height: MediaQuery.sizeOf(context).height * .7,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 8, 8, 0),
              child: Row(
                children: [
                  const Expanded(child: Text('Screen text', style: Face.title)),
                  TextButton(
                    onPressed: () {
                      Clipboard.setData(ClipboardData(text: text));
                      Navigator.pop(context);
                    },
                    child: const Text('Copy all'),
                  ),
                ],
              ),
            ),
            const Divider(height: 1, thickness: 1),
            Expanded(
              child: SingleChildScrollView(
                padding: const EdgeInsets.all(20),
                child: SingleChildScrollView(
                  scrollDirection: Axis.horizontal,
                  child: SelectableText(
                    text,
                    style: SessionViewport.styleFor(12)
                        .copyWith(color: Shade.text),
                  ),
                ),
              ),
            ),
          ],
        ),
      ),
    ),
  );
}

class _FramePainter extends CustomPainter {
  _FramePainter(this.frame, this.cell, this.style, this.images, this.solid);
  final DisplayFrame frame;
  final Size cell;
  final TextStyle style;
  final SceneImages? images;
  final bool solid;

  void paintImages(Canvas canvas, int layer) {
    final scene = frame.scene;
    final decoded = images;
    if (scene == null ||
        decoded == null ||
        decoded.revision != scene.revision) {
      return;
    }
    for (final placement in scene.placements) {
      if (placement.layer != layer) continue;
      final image = decoded[placement.key];
      if (image == null) continue;
      canvas.save();
      canvas.clipRect(
        Rect.fromLTWH(
          placement.clipLeftCells * cell.width,
          placement.clipTopCells * cell.height,
          placement.clipWidthCells * cell.width,
          placement.clipHeightCells * cell.height,
        ),
      );
      canvas.drawImageRect(
        image,
        Rect.fromLTWH(
          placement.sourceX.toDouble(),
          placement.sourceY.toDouble(),
          placement.sourceWidth.toDouble(),
          placement.sourceHeight.toDouble(),
        ),
        Rect.fromLTWH(
          placement.leftCells * cell.width,
          placement.topCells * cell.height,
          placement.widthCells * cell.width,
          placement.heightCells * cell.height,
        ),
        Paint()..filterQuality = FilterQuality.medium,
      );
      canvas.restore();
    }
  }

  /// A single-width printable ASCII cell, which advances exactly one cell.
  bool _plain(int index) {
    final glyph = frame.text[index];
    if (glyph.length != 1 ||
        frame.styles[index] & (Cells.wide | Cells.wideSpacer) != 0) {
      return false;
    }
    final unit = glyph.codeUnitAt(0);
    return unit > 0x20 && unit < 0x7f;
  }

  /// Whether cell [next] extends the text run starting at [start]: a blank,
  /// or plain text in the same colour and face.
  bool _joins(int start, int next) =>
      frame.text[next] == ' ' &&
          frame.styles[next] & (Cells.wide | Cells.wideSpacer) == 0 ||
      _plain(next) &&
          frame.foreground[next] == frame.foreground[start] &&
          frame.styles[next] & Cells.face == frame.styles[start] & Cells.face;

  Offset at(int index) => Offset(
    (index % frame.columns) * cell.width,
    (index ~/ frame.columns) * cell.height,
  );

  @override
  void paint(Canvas canvas, Size size) {
    canvas.clipRect(Offset.zero & size);
    paintImages(canvas, 0);
    // Separate passes preserve the part of a wide glyph painted over a spacer.
    // Default backgrounds stay transparent so deep images remain visible; the
    // surface behind this canvas is that same colour.
    final fill = Paint();
    for (var row = 0; row < frame.rows; row++) {
      final first = row * frame.columns;
      for (var start = 0; start < frame.columns;) {
        final color = frame.background[first + start];
        var end = start + 1;
        while (end < frame.columns && frame.background[first + end] == color) {
          end++;
        }
        if (color != Cells.ground) {
          canvas.drawRect(
            Rect.fromLTWH(
              start * cell.width,
              row * cell.height,
              (end - start) * cell.width,
              cell.height,
            ),
            fill..color = Color(color),
          );
        }
        start = end;
      }
    }
    paintImages(canvas, 1);
    final stroke = Paint()..strokeWidth = 1;
    // Cells before this index already had their glyph drawn as part of a run.
    var drawn = 0;
    for (var index = 0; index < frame.text.length; index++) {
      final flags = frame.styles[index];
      if (flags & Cells.wideSpacer != 0) continue;
      final origin = at(index);
      final color = Color(frame.foreground[index]);
      final span = cell.width * (flags & Cells.wide != 0 ? 2 : 1);
      final glyph = frame.text[index];
      // Kitty placeholder cells carry image identity, not visible text.
      if (index >= drawn && glyph != ' ' && !Cells.isPlaceholder(glyph)) {
        // One layout per run of same-style ASCII, not one per cell: a full
        // 80x24 repaint drops from about two thousand layouts to a few dozen.
        var end = index + 1;
        if (_plain(index)) {
          final rowEnd = (index ~/ frame.columns + 1) * frame.columns;
          while (end < rowEnd && _joins(index, end)) {
            end++;
          }
          while (frame.text[end - 1] == ' ') {
            end--;
          }
        }
        drawn = end;
        _layout(
          end == index + 1 ? glyph : frame.text.sublist(index, end).join(),
          frame.foreground[index],
          flags & Cells.face,
          style,
        ).paint(canvas, origin);
      }
      final paint = stroke..color = color;
      final y = origin.dy + cell.height - 2;
      final underline = frame.underlines[index];
      if (underline == Cells.underlineSingle ||
          underline == Cells.underlineDouble) {
        canvas.drawLine(
          Offset(origin.dx, y),
          Offset(origin.dx + span, y),
          paint,
        );
        if (underline == Cells.underlineDouble) {
          canvas.drawLine(
            Offset(origin.dx, y - 2),
            Offset(origin.dx + span, y - 2),
            paint,
          );
        }
      } else if (underline == Cells.underlineCurly) {
        final path = Path()..moveTo(origin.dx, y);
        for (double x = 0; x < span; x += 2) {
          path.lineTo(origin.dx + x, y + math.sin(x * math.pi / 4));
        }
        canvas.drawPath(path, paint..style = PaintingStyle.stroke);
      } else if (underline == Cells.underlineDotted ||
          underline == Cells.underlineDashed) {
        final segment = underline == Cells.underlineDotted ? 1.0 : 3.0;
        for (double x = 0; x < span; x += segment + 2) {
          canvas.drawLine(
            Offset(origin.dx + x, y),
            Offset(origin.dx + math.min(x + segment, span), y),
            paint,
          );
        }
      }
      if (flags & Cells.strike != 0) {
        canvas.drawLine(
          origin + Offset(0, cell.height / 2),
          origin + Offset(span, cell.height / 2),
          paint,
        );
      }
    }
    paintImages(canvas, 2);
    if (frame.cursorVisible) {
      final box = Rect.fromLTWH(
        frame.cursorColumn * cell.width,
        frame.cursorRow * cell.height,
        cell.width,
        cell.height,
      );
      if (solid) {
        // A filled block with its glyph cut out in the ground colour.
        canvas.drawRect(box, Paint()..color = Shade.live);
        final index = frame.cursorRow * frame.columns + frame.cursorColumn;
        final glyph = index < frame.text.length ? frame.text[index] : ' ';
        if (glyph != ' ' && !Cells.isPlaceholder(glyph)) {
          _layout(
            glyph,
            Shade.ground.toARGB32(),
            frame.styles[index] & Cells.face,
            style,
          ).paint(canvas, box.topLeft);
        }
      } else {
        canvas.drawRect(
          box.deflate(.5),
          Paint()
            ..color = Shade.live
            ..style = PaintingStyle.stroke
            ..strokeWidth = 1,
        );
      }
    }
  }

  @override
  bool shouldRepaint(covariant _FramePainter oldDelegate) =>
      oldDelegate.frame != frame ||
      oldDelegate.cell != cell ||
      oldDelegate.style != style ||
      oldDelegate.images != images ||
      oldDelegate.solid != solid;
}
