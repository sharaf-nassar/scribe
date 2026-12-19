import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/cells.dart';

/// The value a Rust source file gives a constant, as written there.
int _constant(String source, String name) {
  final match = RegExp('$name: u16 = (\\d+)(?: << (\\d+))?;')
      .firstMatch(source);
  if (match == null) fail('$name is not defined as expected');
  return int.parse(match[1]!) << int.parse(match[2] ?? '0');
}

void main() {
  test('the cell numbers are the ones the Rust side writes', () {
    // The style bits travel from the computer untouched.
    final wire = File('../../crates/scribe-remote-core/src/frame.rs')
        .readAsStringSync();
    expect(Cells.bold, _constant(wire, 'BOLD'));
    expect(Cells.italic, _constant(wire, 'ITALIC'));
    expect(Cells.strike, _constant(wire, 'STRIKE'));
    expect(Cells.wide, _constant(wire, 'WIDE'));
    expect(Cells.wideSpacer, _constant(wire, 'WIDE_SPACER'));

    // The underline numbers and the default background are this app's own.
    final adapter = File('rust/src/api/simple.rs').readAsStringSync();
    for (final (name, number) in [
      ('Single', Cells.underlineSingle),
      ('Double', Cells.underlineDouble),
      ('Curly', Cells.underlineCurly),
      ('Dotted', Cells.underlineDotted),
      ('Dashed', Cells.underlineDashed),
    ]) {
      expect(adapter, contains('Underline::$name => $number,'));
    }
    final ground = Cells.ground.toRadixString(16);
    expect(adapter, contains('Color::Named(257) => 0x$ground,'));

    final scene = File('../../crates/scribe-remote-core/src/image_scene.rs')
        .readAsStringSync();
    expect(scene, contains(r"KITTY_IMAGE_PLACEHOLDER: char = '\u{10eeee}';"));
    expect(Cells.imagePlaceholder.runes.single, 0x10eeee);
  });
}
