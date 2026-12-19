import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'cells.dart';

/// The Console palette: one ground, hairlines instead of cards, and colour
/// used only to report state. Shared with the desktop settings window.
abstract final class Shade {
  static const ground = Color(0xff0c0d0f);
  static const raised = Color(0xff17181c);
  static const hairline = Color(0x0fffffff);
  static const edge = Color(0x1fffffff);
  static const wash = Color(0x0cffffff);
  static const text = Color(0xffedeef1);
  static const dim = Color(0xff9aa0a8);
  static const quiet = Color(0xff7d838d);
  static const live = Color(0xff6e8bff);
  static const attention = Color(0xffe9b44c);
  static const ok = Color(0xff5fc48c);
  static const error = Color(0xffff7a70);

  /// The desktop's two chrome surfaces, as its default theme paints them:
  /// the pane fill terminals sit on, and the lighter ground behind panes
  /// and tab bars.
  static const pane = Color(Cells.ground);
  static const windowGround = Color(0xff1d1f23);
}

const uiFont = 'IBMPlexSans';
const monoFont = 'JetBrainsMono';

/// Type roles. Interface text is Plex; anything the machine produced is mono.
abstract final class Face {
  static const display = TextStyle(
    fontSize: 28,
    height: 1.15,
    fontWeight: FontWeight.w500,
    letterSpacing: -0.5,
    color: Shade.text,
  );
  static const title = TextStyle(
    fontSize: 16,
    height: 1.3,
    fontWeight: FontWeight.w500,
    letterSpacing: -0.1,
    color: Shade.text,
  );
  static const body = TextStyle(fontSize: 15, height: 1.45, color: Shade.dim);
  static const caption = TextStyle(
    fontSize: 13,
    height: 1.4,
    color: Shade.quiet,
  );
  static const tag = TextStyle(
    fontSize: 12,
    height: 1.3,
    fontWeight: FontWeight.w500,
    color: Shade.quiet,
  );
  static const section = TextStyle(
    fontSize: 11,
    height: 1,
    fontWeight: FontWeight.w500,
    letterSpacing: 1.5,
    color: Shade.quiet,
  );
  static const data = TextStyle(
    fontFamily: monoFont,
    fontSize: 12,
    height: 1.35,
    color: Shade.quiet,
  );
  static const key = TextStyle(
    fontFamily: monoFont,
    fontSize: 13,
    height: 1,
    fontWeight: FontWeight.w500,
    color: Shade.dim,
  );
}

/// Light status-bar and navigation icons over the dark ground, edge to edge.
const systemBars = SystemUiOverlayStyle(
  statusBarColor: Colors.transparent,
  statusBarIconBrightness: Brightness.light,
  statusBarBrightness: Brightness.dark,
  systemNavigationBarColor: Colors.transparent,
  systemNavigationBarIconBrightness: Brightness.light,
  systemNavigationBarContrastEnforced: false,
);

const _shape = RoundedRectangleBorder(
  borderRadius: BorderRadius.all(Radius.circular(4)),
);

final ThemeData scribeTheme = ThemeData(
  brightness: Brightness.dark,
  fontFamily: uiFont,
  scaffoldBackgroundColor: Shade.ground,
  canvasColor: Shade.ground,
  splashFactory: NoSplash.splashFactory,
  highlightColor: Shade.wash,
  dividerColor: Shade.hairline,
  colorScheme: const ColorScheme.dark(
    surface: Shade.ground,
    onSurface: Shade.text,
    onSurfaceVariant: Shade.dim,
    surfaceContainerHigh: Shade.raised,
    primary: Shade.text,
    onPrimary: Shade.ground,
    secondary: Shade.live,
    onSecondary: Shade.ground,
    error: Shade.error,
    onError: Shade.ground,
    outline: Shade.edge,
    outlineVariant: Shade.hairline,
  ),
  textTheme: const TextTheme(
    bodyLarge: Face.body,
    bodyMedium: Face.body,
    bodySmall: Face.caption,
    titleMedium: Face.title,
    labelLarge: Face.title,
  ),
  appBarTheme: const AppBarTheme(systemOverlayStyle: systemBars),
  textSelectionTheme: const TextSelectionThemeData(
    cursorColor: Shade.live,
    selectionColor: Color(0x556e8bff),
    selectionHandleColor: Shade.live,
  ),
  inputDecorationTheme: const InputDecorationTheme(
    isDense: true,
    labelStyle: Face.caption,
    floatingLabelStyle: Face.caption,
    hintStyle: TextStyle(color: Shade.quiet),
    contentPadding: EdgeInsets.symmetric(horizontal: 12, vertical: 14),
    enabledBorder: OutlineInputBorder(
      borderRadius: BorderRadius.all(Radius.circular(4)),
      borderSide: BorderSide(color: Shade.edge),
    ),
    focusedBorder: OutlineInputBorder(
      borderRadius: BorderRadius.all(Radius.circular(4)),
      borderSide: BorderSide(color: Shade.live, width: 1.5),
    ),
  ),
  filledButtonTheme: FilledButtonThemeData(
    style: FilledButton.styleFrom(
      backgroundColor: Shade.text,
      foregroundColor: Shade.ground,
      disabledBackgroundColor: Shade.wash,
      disabledForegroundColor: Shade.quiet,
      minimumSize: const Size(48, 48),
      padding: const EdgeInsets.symmetric(horizontal: 18),
      textStyle: const TextStyle(
        fontFamily: uiFont,
        fontSize: 15,
        fontWeight: FontWeight.w500,
      ),
      shape: _shape,
    ),
  ),
  outlinedButtonTheme: OutlinedButtonThemeData(
    style: OutlinedButton.styleFrom(
      foregroundColor: Shade.text,
      disabledForegroundColor: Shade.quiet,
      minimumSize: const Size(48, 48),
      padding: const EdgeInsets.symmetric(horizontal: 18),
      side: const BorderSide(color: Shade.edge),
      textStyle: const TextStyle(
        fontFamily: uiFont,
        fontSize: 15,
        fontWeight: FontWeight.w500,
      ),
      shape: _shape,
    ),
  ),
  textButtonTheme: TextButtonThemeData(
    style: TextButton.styleFrom(
      foregroundColor: Shade.text,
      minimumSize: const Size(48, 48),
      padding: const EdgeInsets.symmetric(horizontal: 12),
      textStyle: const TextStyle(
        fontFamily: uiFont,
        fontSize: 15,
        fontWeight: FontWeight.w500,
      ),
      shape: _shape,
    ),
  ),
  iconButtonTheme: IconButtonThemeData(
    style: IconButton.styleFrom(
      foregroundColor: Shade.dim,
      minimumSize: const Size(48, 48),
      shape: _shape,
    ),
  ),
  bottomSheetTheme: const BottomSheetThemeData(
    backgroundColor: Shade.raised,
    modalBackgroundColor: Shade.raised,
    modalBarrierColor: Color(0xb3000000),
    elevation: 0,
    shape: RoundedRectangleBorder(
      borderRadius: BorderRadius.vertical(top: Radius.circular(8)),
    ),
  ),
  pageTransitionsTheme: const PageTransitionsTheme(
    builders: {TargetPlatform.android: SlidePageTransitions()},
  ),
);

/// Screens slide in from the right and out to the left, moved and never
/// faded, so a transition needs no full-screen offscreen buffer.
class SlidePageTransitions extends PageTransitionsBuilder {
  const SlidePageTransitions();

  @override
  Duration get transitionDuration => const Duration(milliseconds: 260);

  @override
  Widget buildTransitions<T>(
    PageRoute<T> route,
    BuildContext context,
    Animation<double> animation,
    Animation<double> secondaryAnimation,
    Widget child,
  ) {
    if (MediaQuery.disableAnimationsOf(context)) return child;
    Animation<Offset> slide(Animation<double> parent, Offset from, Offset to) =>
        Tween(begin: from, end: to).animate(
          CurvedAnimation(
            parent: parent,
            curve: Curves.easeOutCubic,
            reverseCurve: Curves.easeInCubic,
          ),
        );
    return SlideTransition(
      position: slide(animation, const Offset(1, 0), Offset.zero),
      child: SlideTransition(
        position: slide(secondaryAnimation, Offset.zero, const Offset(-.25, 0)),
        child: child,
      ),
    );
  }
}

/// Line icons on a 24 grid with one stroke weight, so the chrome reads as one
/// set instead of the platform's filled glyphs.
enum Glyph {
  back,
  more,
  plus,
  search,
  chevron,
  keyboard,
  compose,
  fit,
  down,
  close,
  check,
  refresh,
}

class GlyphIcon extends StatelessWidget {
  const GlyphIcon(this.glyph, {super.key, this.size = 22, this.color});
  final Glyph glyph;
  final double size;
  final Color? color;

  @override
  Widget build(BuildContext context) => CustomPaint(
    size: Size.square(size),
    painter: _GlyphPainter(
      glyph,
      color ?? IconTheme.of(context).color ?? Shade.dim,
    ),
  );
}

class _GlyphPainter extends CustomPainter {
  _GlyphPainter(this.glyph, this.color);
  final Glyph glyph;
  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    canvas.scale(size.width / 24);
    final pen = Paint()
      ..color = color
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.6
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round;
    final dot = Paint()..color = color;
    Path line(List<double> points) {
      final path = Path()..moveTo(points[0], points[1]);
      for (var index = 2; index < points.length; index += 2) {
        path.lineTo(points[index], points[index + 1]);
      }
      return path;
    }

    void strokes(List<List<double>> lines) {
      for (final points in lines) {
        canvas.drawPath(line(points), pen);
      }
    }

    switch (glyph) {
      case Glyph.back:
        strokes([
          [15, 5, 8, 12, 15, 19],
        ]);
      case Glyph.chevron:
        strokes([
          [9, 5, 16, 12, 9, 19],
        ]);
      case Glyph.more:
        for (final y in const [5.0, 12.0, 19.0]) {
          canvas.drawCircle(Offset(12, y), 1.5, dot);
        }
      case Glyph.plus:
        strokes([
          [12, 5, 12, 19],
          [5, 12, 19, 12],
        ]);
      case Glyph.close:
        strokes([
          [6, 6, 18, 18],
          [18, 6, 6, 18],
        ]);
      case Glyph.check:
        strokes([
          [5, 12.5, 10, 17.5, 19, 7],
        ]);
      case Glyph.down:
        strokes([
          [12, 5, 12, 19],
          [6, 13, 12, 19, 18, 13],
        ]);
      case Glyph.search:
        canvas.drawCircle(const Offset(11, 11), 6, pen);
        strokes([
          [15.5, 15.5, 20, 20],
        ]);
      case Glyph.keyboard:
        canvas.drawRRect(
          RRect.fromLTRBR(3, 6, 21, 18, const Radius.circular(1.5)),
          pen,
        );
        strokes([
          [8, 14.5, 16, 14.5],
        ]);
        for (final x in const [7.5, 12.0, 16.5]) {
          canvas.drawCircle(Offset(x, 10), 0.9, dot);
        }
      case Glyph.compose:
        strokes([
          [4, 20, 8, 20, 18, 10, 14, 6, 4, 16, 4, 20],
          [12.5, 7.5, 16.5, 11.5],
        ]);
      case Glyph.fit:
        strokes([
          [4, 8, 4, 5, 7, 5],
          [20, 8, 20, 5, 17, 5],
          [4, 16, 4, 19, 7, 19],
          [20, 16, 20, 19, 17, 19],
        ]);
      case Glyph.refresh:
        canvas.drawArc(
          const Rect.fromLTRB(5, 5, 19, 19),
          -1.2,
          5.2,
          false,
          pen,
        );
        strokes([
          [14.5, 4, 17.5, 5.6, 15.9, 8.6],
        ]);
    }
  }

  @override
  bool shouldRepaint(covariant _GlyphPainter oldDelegate) =>
      oldDelegate.glyph != glyph || oldDelegate.color != color;
}
