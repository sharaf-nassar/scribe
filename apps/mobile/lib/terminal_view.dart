import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'src/rust/api/simple.dart';

/// Decoded canonical images for one scene revision. Replacing the revision
/// disposes every previous image; nothing is written to disk.
class SceneImages {
  SceneImages._(this.revision, this._images);
  final BigInt revision;
  final Map<String, ui.Image> _images;

  static Future<SceneImages> decode(DisplayScene scene) async {
    final images = <String, ui.Image>{};
    for (final image in scene.images) {
      final completer = Completer<ui.Image>();
      ui.decodeImageFromPixels(
        image.rgba,
        image.width,
        image.height,
        ui.PixelFormat.rgba8888,
        completer.complete,
      );
      images[image.key] = await completer.future;
    }
    return SceneImages._(scene.revision, images);
  }

  ui.Image? operator [](String key) => _images[key];

  void dispose() {
    for (final image in _images.values) {
      image.dispose();
    }
    _images.clear();
  }
}

/// Display-only surface. Local font/viewport changes never resize the host PTY.
class SessionViewport extends StatelessWidget {
  const SessionViewport({
    super.key,
    required this.frame,
    required this.fontSize,
    this.images,
  });
  final DisplayFrame frame;
  final double fontSize;
  final SceneImages? images;

  String get transcript => List.generate(
    frame.rows,
    (row) => List.generate(frame.columns, (column) {
      final index = row * frame.columns + column;
      if (frame.styles[index] & 128 != 0) return '';
      final glyph = frame.text[index];
      return glyph.startsWith('\u{10eeee}') ? ' ' : glyph;
    }).join().trimRight(),
  ).join('\n');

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

  @override
  Widget build(BuildContext context) {
    final style = styleFor(fontSize);
    final cell = cellFor(fontSize);
    return Column(
      children: [
        Expanded(
          child: Semantics(
            label: 'Terminal viewport\n$transcript',
            child: ExcludeSemantics(
              child: SingleChildScrollView(
                child: SingleChildScrollView(
                  scrollDirection: Axis.horizontal,
                  child: RepaintBoundary(
                    key: const ValueKey('terminal-pixels'),
                    child: CustomPaint(
                      size: Size(
                        frame.columns * cell.width,
                        frame.rows * cell.height,
                      ),
                      painter: _FramePainter(frame, cell, style, images),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
        Row(
          mainAxisAlignment: MainAxisAlignment.spaceBetween,
          children: [
            Padding(
              padding: const EdgeInsets.only(left: 16),
              child: Text(
                '${frame.columns} × ${frame.rows} · ${frame.historyOffset == 0 ? 'Live' : '${frame.historyOffset} rows back'}${_sceneNote(frame.scene)}',
                semanticsLabel:
                    '${frame.columns} columns by ${frame.rows} rows, ${frame.historyOffset == 0 ? 'live' : '${frame.historyOffset} rows back'}${_sceneNote(frame.scene)}',
              ),
            ),
            TextButton(
              onPressed: () => showModalBottomSheet<void>(
                context: context,
                isScrollControlled: true,
                builder: (context) => SafeArea(
                  child: Padding(
                    padding: const EdgeInsets.all(16),
                    child: SizedBox(
                      height: MediaQuery.sizeOf(context).height * .65,
                      child: Column(
                        children: [
                          Row(
                            mainAxisAlignment: MainAxisAlignment.spaceBetween,
                            children: [
                              const Text(
                                'Screen text',
                                style: TextStyle(fontSize: 20),
                              ),
                              TextButton(
                                onPressed: () => Clipboard.setData(
                                  ClipboardData(text: transcript),
                                ),
                                child: const Text('Copy all'),
                              ),
                            ],
                          ),
                          Expanded(
                            child: SingleChildScrollView(
                              child: SelectableText(transcript, style: style),
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
              child: const Text('Select / copy'),
            ),
          ],
        ),
      ],
    );
  }
}

String _sceneNote(DisplayScene? scene) {
  if (scene == null) return '';
  return scene.overBudget ? ' · images exceed the 8 MiB phone budget' : '';
}

class _FramePainter extends CustomPainter {
  _FramePainter(this.frame, this.cell, this.style, this.images);
  final DisplayFrame frame;
  final Size cell;
  final TextStyle style;
  final SceneImages? images;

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

  Offset at(int index) => Offset(
    (index % frame.columns) * cell.width,
    (index ~/ frame.columns) * cell.height,
  );

  @override
  void paint(Canvas canvas, Size size) {
    canvas.clipRect(Offset.zero & size);
    paintImages(canvas, 0);
    // Separate passes preserve the part of a wide glyph painted over a spacer.
    // Default backgrounds stay transparent so deep images remain visible.
    for (var index = 0; index < frame.text.length; index++) {
      if (frame.background[index] == 0xff101216 && frame.scene != null) {
        continue;
      }
      canvas.drawRect(
        at(index) & cell,
        Paint()..color = Color(frame.background[index]),
      );
    }
    paintImages(canvas, 1);
    for (var index = 0; index < frame.text.length; index++) {
      final flags = frame.styles[index];
      if (flags & 128 != 0) continue;
      final origin = at(index);
      final color = Color(frame.foreground[index]);
      final span = cell.width * (flags & 64 != 0 ? 2 : 1);
      final glyph = frame.text[index];
      // Kitty placeholder cells carry image identity, not visible text.
      if (glyph != ' ' && !glyph.startsWith('\u{10eeee}')) {
        final painter = TextPainter(
          text: TextSpan(
            text: frame.text[index],
            style: style.copyWith(
              color: color,
              fontWeight: flags & 1 != 0 ? FontWeight.bold : FontWeight.normal,
              fontStyle: flags & 4 != 0 ? FontStyle.italic : FontStyle.normal,
            ),
          ),
          textDirection: TextDirection.ltr,
        )..layout();
        painter.paint(canvas, origin);
        painter.dispose();
      }
      final paint = Paint()
        ..color = color
        ..strokeWidth = 1;
      final y = origin.dy + cell.height - 2;
      final underline = frame.underlines[index];
      if (underline == 1 || underline == 2) {
        canvas.drawLine(
          Offset(origin.dx, y),
          Offset(origin.dx + span, y),
          paint,
        );
        if (underline == 2) {
          canvas.drawLine(
            Offset(origin.dx, y - 2),
            Offset(origin.dx + span, y - 2),
            paint,
          );
        }
      } else if (underline == 3) {
        final path = Path()..moveTo(origin.dx, y);
        for (double x = 0; x < span; x += 2) {
          path.lineTo(origin.dx + x, y + math.sin(x * math.pi / 4));
        }
        canvas.drawPath(path, paint..style = PaintingStyle.stroke);
      } else if (underline == 4 || underline == 5) {
        final segment = underline == 4 ? 1.0 : 3.0;
        for (double x = 0; x < span; x += segment + 2) {
          canvas.drawLine(
            Offset(origin.dx + x, y),
            Offset(origin.dx + math.min(x + segment, span), y),
            paint,
          );
        }
      }
      if (flags & 32 != 0) {
        canvas.drawLine(
          origin + Offset(0, cell.height / 2),
          origin + Offset(span, cell.height / 2),
          paint,
        );
      }
    }
    paintImages(canvas, 2);
    if (frame.cursorVisible) {
      canvas.drawRect(
        Rect.fromLTWH(
          frame.cursorColumn * cell.width,
          frame.cursorRow * cell.height,
          cell.width,
          cell.height,
        ),
        Paint()
          ..color = const Color(0xff9dcdb6)
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1,
      );
    }
  }

  @override
  bool shouldRepaint(covariant _FramePainter oldDelegate) =>
      oldDelegate.frame != frame ||
      oldDelegate.cell != cell ||
      oldDelegate.style != style ||
      oldDelegate.images != images;
}
