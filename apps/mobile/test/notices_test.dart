import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:scribe_mobile/notices.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'bundled notices cover the font, native crates and Scribe itself',
    () async {
      final entries = await bundledLicenses().toList();
      final packages = entries.expand((entry) => entry.packages).toSet();
      expect(packages, contains('JetBrains Mono'));
      expect(packages, contains('IBM Plex Sans'));
      expect(packages.where((name) => name.startsWith('rustls ')), isNotEmpty);
      expect(packages.length, greaterThan(140));
      String text(LicenseEntry entry) =>
          entry.paragraphs.map((paragraph) => paragraph.text).join('\n');
      final own = entries.singleWhere(
        (entry) =>
            entry.packages.any((name) => name.startsWith('scribe_mobile ')),
      );
      expect(text(own), contains('GNU GENERAL PUBLIC LICENSE'));
      expect(entries.every((entry) => text(entry).isNotEmpty), isTrue);
    },
  );
}
