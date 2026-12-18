import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/services.dart';
import 'package:scribe_mobile/src/rust/api/simple.dart';

/// Load the bundled faces; without them every glyph is a test-font box.
Future<void> loadFonts() async {
  for (final (family, files) in const [
    ('IBMPlexSans', ['IBMPlexSans-Regular', 'IBMPlexSans-Medium']),
    (
      'JetBrainsMono',
      [
        'JetBrainsMono-Regular',
        'JetBrainsMono-Bold',
        'JetBrainsMono-Italic',
        'JetBrainsMono-BoldItalic',
      ],
    ),
  ]) {
    final loader = FontLoader(family);
    for (final file in files) {
      loader.addFont(
        File('assets/fonts/$file.ttf')
            .readAsBytes()
            .then((bytes) => ByteData.sublistView(bytes)),
      );
    }
    await loader.load();
  }
}

const viewing = ControlState(yours: false, canClaim: true, pending: false);
const controllingState = ControlState(
  yours: true,
  canClaim: false,
  pending: false,
);

/// A frame showing [lines]; `{g}`, `{a}`, `{q}` and `{w}` switch colour.
DisplayFrame frameOf(
  List<String> lines, {
  required int columns,
  required int rows,
  ControlState control = viewing,
  int history = 0,
  int historyOffset = 0,
  (int, int)? cursor,
}) {
  const colors = {
    'w': 0xffe6e8ed,
    'q': 0xff7d838d,
    'g': 0xff8fd6a4,
    'a': 0xffd7a65a,
    'b': 0xff6e8bff,
  };
  final count = columns * rows;
  final text = List.filled(count, ' ');
  final foreground = Uint32List(count)..fillRange(0, count, colors['w']!);
  final first = rows - lines.length;
  for (var line = 0; line < lines.length; line++) {
    var color = colors['w']!, column = 0;
    final runes = lines[line].runes.toList();
    for (var index = 0; index < runes.length && column < columns; index++) {
      if (runes[index] == 0x7b &&
          index + 2 < runes.length &&
          runes[index + 2] == 0x7d) {
        color = colors[String.fromCharCode(runes[index + 1])] ?? color;
        index += 2;
        continue;
      }
      final cell = (first + line) * columns + column++;
      if (first + line < 0) continue;
      text[cell] = String.fromCharCode(runes[index]);
      foreground[cell] = color;
    }
  }
  return DisplayFrame(
    control: control,
    columns: columns,
    rows: rows,
    text: text,
    foreground: foreground,
    background: Uint32List(count)..fillRange(0, count, 0xff101216),
    styles: Uint16List(count),
    underlines: Uint8List(count),
    cursorColumn: cursor?.$1 ?? 0,
    cursorRow: cursor?.$2 ?? 0,
    cursorVisible: cursor != null,
    historyOffset: historyOffset,
    availableHistory: history,
  );
}

const agentScreen = [
  r'{q}$ git status --short',
  ' M crates/scribe-server/src/ipc_server.rs',
  ' M crates/scribe-client/src/lan.rs',
  ' M lat.md/server.md',
  '',
  '> fix the approval prompt staying on other windows',
  '',
  '● The server never tells the other windows the request',
  '  ended. I\'ll add a withdrawal message and gate it on a',
  '  capability so older clients are skipped.',
  '',
  '{g}● Update(crates/scribe-server/src/ipc_server.rs)',
  '{q}  ⎿  Updated with 31 additions and 12 removals',
  '',
  '● I\'ll run the new withdrawal test before committing.',
  '',
  '{g}● Bash(cargo test -p scribe-server an_ended_lan)',
  '{q}  ⎿  Running…',
  '',
  '{a}╭──────────────────────────────────────────────────────╮',
  '{a}│{w} Bash command                                         {a}│',
  '{a}│                                                      │',
  '{a}│{w}   cargo test -p scribe-server an_ended_lan           {a}│',
  '{a}│{q}   Run the new approval withdrawal test               {a}│',
  '{a}│                                                      │',
  '{a}│{w} Do you want to proceed?                              {a}│',
  '{a}│{b} ❯ 1. Yes                                             {a}│',
  '{a}│{w}   2. Yes, and don\'t ask again for cargo test         {a}│',
  '{a}│{w}   3. No, and tell Claude what to do differently      {a}│',
  '{a}╰──────────────────────────────────────────────────────╯',
];

const sampleSessions = [
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000001',
    title: 'claude · LAN approval fix',
    workspace: 'scribe',
    cwd: '/home/mamba/work/scribe',
    state: 'PermissionPrompt',
  ),
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000002',
    title: 'codex · release notes',
    workspace: 'quill',
    cwd: '/home/mamba/work/quill',
    state: 'WaitingForInput',
  ),
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000003',
    title: 'claude · mobile redesign',
    workspace: 'scribe',
    cwd: '/home/mamba/work/scribe/apps/mobile',
    state: 'Processing',
  ),
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000004',
    title: 'zsh',
    workspace: 'scribe',
    cwd: '/home/mamba/work/scribe',
  ),
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000005',
    title: 'pi · beads triage',
    workspace: 'scribe',
    cwd: '/home/mamba/work/scribe',
    state: 'WaitingForBackground',
  ),
  SessionRow(
    id: '9f8e7d6c-0000-4000-8000-000000000006',
    title: 'zsh',
    workspace: 'quill',
    cwd: '/home/mamba/work/quill',
  ),
  SessionRow(
    id: '0a1b2c3d-0000-4000-8000-000000000007',
    title: 'claude · indexer',
    workspace: 'quill',
    cwd: '/home/mamba/work/quill/crates/index',
    state: 'IdlePrompt',
  ),
];
