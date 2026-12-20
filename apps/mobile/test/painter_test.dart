import 'dart:io';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/src/rust/api/simple.dart';
import 'package:scribe_mobile/terminal_view.dart';

const _columns = 40, _rows = 4, _fontSize = 14.0;

/// The obvious rendering the viewport must match: every glyph laid out and
/// painted in its own cell.
class _PerCell extends CustomPainter {
  _PerCell(this.frame);
  final DisplayFrame frame;

  @override
  void paint(Canvas canvas, Size size) {
    final cell = SessionViewport.cellFor(_fontSize);
    for (var index = 0; index < frame.text.length; index++) {
      final flags = frame.styles[index];
      if (flags & 128 != 0 || frame.text[index] == ' ') continue;
      final painter = TextPainter(
        text: TextSpan(
          text: frame.text[index],
          style: SessionViewport.styleFor(_fontSize).copyWith(
            color: Color(frame.foreground[index]),
            fontWeight: flags & 1 != 0 ? FontWeight.bold : FontWeight.normal,
            fontStyle: flags & 4 != 0 ? FontStyle.italic : FontStyle.normal,
          ),
        ),
        textDirection: TextDirection.ltr,
      )..layout();
      painter.paint(
        canvas,
        Offset(
          (index % _columns) * cell.width,
          (index ~/ _columns) * cell.height,
        ),
      );
      painter.dispose();
    }
  }

  @override
  bool shouldRepaint(_PerCell oldDelegate) => false;
}

DisplayFrame _frame() {
  final count = _columns * _rows;
  final text = List.filled(count, ' ');
  final foreground = Uint32List(count)..fillRange(0, count, 0xffe6e8ed);
  final background = Uint32List(count)..fillRange(0, count, 0xff101216);
  final styles = Uint16List(count);
  void write(
    int row,
    int column,
    String value, {
    int color = 0xffe6e8ed,
    int style = 0,
  }) {
    final glyphs = value.runes.map(String.fromCharCode).toList();
    for (var offset = 0; offset < glyphs.length; offset++) {
      final index = row * _columns + column + offset;
      text[index] = glyphs[offset];
      foreground[index] = color;
      styles[index] = style;
    }
  }

  // A full-width row shows any drift between run advance and the cell grid.
  write(0, 0, 'The quick brown fox -> jumps != over fi');
  // Colour and face changes split runs; blanks join them.
  write(1, 0, 'plain');
  write(1, 6, 'bold', style: 1);
  write(1, 11, 'italic', style: 4);
  write(1, 18, 'green words here', color: 0xff9dcdb6);
  // Non-ASCII and wide glyphs stay per cell, between ASCII runs.
  write(2, 0, 'caf\u00e9 na\u00efve');
  write(2, 12, '\u6f22');
  styles[2 * _columns + 12] = 64;
  styles[2 * _columns + 13] = 128;
  write(2, 14, 'after wide');
  // A coloured background run for the fill check.
  for (var column = 4; column < 12; column++) {
    background[3 * _columns + column] = 0xff3050a0;
  }
  return DisplayFrame(
    control: const ControlState(
      yours: false,
      canClaim: false,
      pending: false,
      shared: false,
    ),
    columns: _columns,
    rows: _rows,
    text: text,
    foreground: foreground,
    background: background,
    styles: styles,
    underlines: Uint8List(count),
    cursorColumn: 0,
    cursorRow: 0,
    cursorVisible: false,
    historyOffset: 0,
    availableHistory: 0,
    wheel: false,
  );
}

Future<ByteData> _pixels(WidgetTester tester, Key key) async {
  final boundary = tester.renderObject<RenderRepaintBoundary>(find.byKey(key));
  final image = await boundary.toImage();
  final data = (await image.toByteData(format: ui.ImageByteFormat.rawRgba))!;
  image.dispose();
  return data;
}

void main() {
  testWidgets('run-batched text paints the same pixels as per-cell text', (
    tester,
  ) async {
    await tester.runAsync(() async {
      for (final face in ['Regular', 'Bold', 'Italic', 'BoldItalic']) {
        final loader = FontLoader('JetBrainsMono')
          ..addFont(
            File('assets/fonts/JetBrainsMono-$face.ttf')
                .readAsBytes()
                .then((bytes) => ByteData.sublistView(bytes)),
          );
        await loader.load();
      }
    });
    final frame = _frame();
    final cell = SessionViewport.cellFor(_fontSize);
    final size = Size(_columns * cell.width, _rows * cell.height);
    await tester.binding.setSurfaceSize(const Size(900, 700));
    addTearDown(() => tester.binding.setSurfaceSize(null));
    await tester.pumpWidget(
      MaterialApp(
        theme: ThemeData(scaffoldBackgroundColor: const Color(0xff101216)),
        home: Scaffold(
          body: Column(
            children: [
              SizedBox(
                height: 300,
                child: SessionViewport(frame: frame, fontSize: _fontSize),
              ),
              RepaintBoundary(
                key: const ValueKey('reference'),
                child: CustomPaint(size: size, painter: _PerCell(frame)),
              ),
            ],
          ),
        ),
      ),
    );
    late ByteData actual, expected;
    await tester.runAsync(() async {
      actual = await _pixels(tester, const ValueKey('terminal-pixels'));
      expected = await _pixels(tester, const ValueKey('reference'));
    });
    expect(actual.lengthInBytes, expected.lengthInBytes);
    final width = size.width.ceil();
    // Ignore the coloured fill on the last row; the reference paints text only.
    final textBytes = (3 * cell.height).floor() * width * 4;
    var inked = 0, different = 0;
    for (var offset = 0; offset < textBytes; offset += 4) {
      if (expected.getUint8(offset + 3) != 0) inked++;
      for (var channel = 0; channel < 4; channel++) {
        if ((actual.getUint8(offset + channel) -
                    expected.getUint8(offset + channel))
                .abs() >
            8) {
          different++;
          break;
        }
      }
    }
    expect(inked, greaterThan(1000), reason: 'the reference painted no text');
    expect(different, 0, reason: '$different of $inked inked pixels differ');
    // The merged background run is filled edge to edge.
    final x = (8 * cell.width).round(), y = (3.5 * cell.height).round();
    final fill = (y * width + x) * 4;
    expect(actual.getUint8(fill), 0x30);
    expect(actual.getUint8(fill + 1), 0x50);
    expect(actual.getUint8(fill + 2), 0xa0);
  });
}
