import 'src/rust/api/simple.dart';

/// What the numbers in a [DisplayFrame] mean. The style bits are the ones
/// `scribe_remote_core::frame::CellStyle` fixes on the wire, and the rest are
/// chosen by the Rust side of this app; a test holds each to its source.
abstract final class Cells {
  static const bold = 1;
  static const italic = 1 << 2;
  static const strike = 1 << 5;

  /// A character two cells wide, and the empty cell that follows it.
  static const wide = 1 << 6;
  static const wideSpacer = 1 << 7;

  /// What decides the typeface of a run of text.
  static const face = bold | italic;

  static const underlineSingle = 1;
  static const underlineDouble = 2;
  static const underlineCurly = 3;
  static const underlineDotted = 4;
  static const underlineDashed = 5;

  /// The background of a cell that has none of its own, where the pane's
  /// fill shows through.
  static const ground = 0xff101216;

  /// The glyph Kitty puts where an image will be drawn, which is never text.
  static const imagePlaceholder = '\u{10eeee}';

  /// Whether a cell's text is an image placeholder.
  static bool isPlaceholder(String glyph) => glyph.startsWith(imagePlaceholder);
}
