import 'dart:ui' as ui;

import 'package:flutter/material.dart';

import 'src/rust/api/simple.dart';

/// Fixed-grid local fixture. Widget layout never resizes the Rust terminal.
class TerminalViewport extends StatelessWidget {
  const TerminalViewport({
    super.key,
    required this.frame,
    required this.image,
    required this.placement,
  });

  final ProbeFrame frame;
  final ui.Image? image;
  final ProbeImage? placement;

  static const textStyle = TextStyle(
    fontFamily: 'JetBrainsMono',
    fontSize: 14,
    height: 1.25,
  );

  @override
  Widget build(BuildContext context) {
    final measure = TextPainter(
      text: const TextSpan(text: 'M', style: textStyle),
      textDirection: TextDirection.ltr,
    )..layout();
    final cell = Size(measure.width, measure.height.ceilToDouble());
    measure.dispose();
    final transcript = List.generate(frame.rows, (row) {
      return List.generate(frame.cols, (column) {
        final index = row * frame.cols + column;
        return frame.wideSpacers[index] ? '' : frame.text[index];
      }).join().trimRight();
    }).join('\n');

    return Semantics(
      key: const ValueKey('terminal-transcript'),
      label: 'Local terminal fixture\n$transcript',
      child: ExcludeSemantics(
        child: SingleChildScrollView(
          child: SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: RepaintBoundary(
              key: const ValueKey('terminal-pixels'),
              child: CustomPaint(
                key: const ValueKey('terminal-canvas'),
                size: Size(frame.cols * cell.width, frame.rows * cell.height),
                painter: _TerminalPainter(frame, image, placement, cell),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _TerminalPainter extends CustomPainter {
  _TerminalPainter(this.frame, this.image, this.placement, this.cell);

  final ProbeFrame frame;
  final ui.Image? image;
  final ProbeImage? placement;
  final Size cell;

  @override
  void paint(Canvas canvas, Size size) {
    canvas.clipRect(Offset.zero & size);
    for (var i = 0; i < frame.text.length; i++) {
      final offset = Offset(
        (i % frame.cols) * cell.width,
        (i ~/ frame.cols) * cell.height,
      );
      canvas.drawRect(
        offset & cell,
        Paint()..color = Color(frame.background[i]),
      );
    }
    // Paint every background first, including wide-character spacer cells.
    // Otherwise a spacer's background erases the preceding glyph's right half.
    for (var i = 0; i < frame.text.length; i++) {
      if (frame.wideSpacers[i] || frame.text[i] == ' ') continue;
      final offset = Offset(
        (i % frame.cols) * cell.width,
        (i ~/ frame.cols) * cell.height,
      );
      final text = TextPainter(
        text: TextSpan(
          text: frame.text[i],
          style: TerminalViewport.textStyle.copyWith(
            color: Color(frame.foreground[i]),
          ),
        ),
        textDirection: TextDirection.ltr,
      )..layout();
      text.paint(canvas, offset);
      text.dispose();
    }
    // Production composition also needs clipping, both screens and z-order.
    final rgba = image;
    final target = placement;
    if (rgba != null && target != null) {
      canvas.drawImageRect(
        rgba,
        Rect.fromLTWH(0, 0, rgba.width.toDouble(), rgba.height.toDouble()),
        Rect.fromLTWH(
          cell.width * target.column,
          cell.height * target.row,
          cell.width * target.columns,
          cell.height * target.rows,
        ),
        Paint()..filterQuality = FilterQuality.none,
      );
    }
    if (frame.cursorVisible) {
      canvas.drawRect(
        Rect.fromLTWH(
          frame.cursorCol * cell.width,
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
  bool shouldRepaint(covariant _TerminalPainter oldDelegate) =>
      oldDelegate.frame != frame ||
      oldDelegate.image != image ||
      oldDelegate.placement != placement ||
      oldDelegate.cell != cell;
}
