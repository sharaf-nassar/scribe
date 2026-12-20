import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import 'connection.dart';
import 'device.dart';
import 'src/rust/api/simple.dart';
import 'storage.dart';
import 'theme.dart';
import 'update.dart';
import 'widgets.dart';

/// Where the app opens: the computers this phone knows, and the ones the
/// local network is advertising right now.
class HostsScreen extends StatefulWidget {
  const HostsScreen(this.connection, this.updater, {super.key});
  final Connection connection;
  final Updater updater;

  @override
  State<HostsScreen> createState() => _HostsScreenState();
}

class _HostsScreenState extends State<HostsScreen> {
  Connection get _link => widget.connection;
  Updater get _updater => widget.updater;

  @override
  void initState() {
    super.initState();
    // Looking costs one short multicast query and trusts nothing it finds.
    unawaited(_link.discover());
  }

  Future<void> _add() async {
    final host = await showModalBottomSheet<SavedHost>(
      context: context,
      isScrollControlled: true,
      builder: (context) => const _AddHostSheet(),
    );
    // Connecting opens the next screen, so the sheet is gone first.
    if (host != null) await _link.connectTo(host);
  }

  Future<void> _manage(SavedHost host) => menuSheet(context, [
    MenuRow(
      'Rename',
      onTap: () {
        Navigator.pop(context);
        unawaited(_rename(host));
      },
    ),
    MenuRow(
      'Forget this computer',
      detail: 'Removes it and its saved fingerprint from $thisDevice.',
      destructive: true,
      onTap: () {
        Navigator.pop(context);
        unawaited(_forget(host));
      },
    ),
  ]);

  Future<void> _rename(SavedHost host) async {
    final name = await showModalBottomSheet<String>(
      context: context,
      isScrollControlled: true,
      builder: (context) => _RenameSheet(host),
    );
    if (name != null) await _link.rename(host, name);
  }

  Future<void> _forget(SavedHost host) async {
    final confirmed = await confirmSheet(
      context,
      title: 'Forget ${host.label}?',
      message: 'This removes it and its saved fingerprint. Connecting again will ask you to check the computer\'s identity.',
      confirm: 'Forget',
      destructive: true,
    );
    if (confirmed) await _link.forget(host);
  }

  /// The app's own update, where there is one or one is under way.
  Widget? _updateNotice() {
    final release = _updater.available;
    final progress = _updater.progress;
    if (_updater.installing) {
      return const Notice(
        'Installing the update. Scribe closes to finish; open it again after.',
        key: ValueKey('update-installing'),
        tone: Tone.live,
      );
    }
    if (progress != null) {
      return Notice(
        'Downloading Scribe ${release?.version ?? ''}: ${(progress * 100).floor()}%',
        key: const ValueKey('update-progress'),
        tone: Tone.live,
      );
    }
    if (_updater.message != null) {
      return Notice(
        _updater.message!,
        key: const ValueKey('update-message'),
        tone: release == null ? Tone.quiet : Tone.error,
        action: release == null ? 'Dismiss' : 'Try again',
        onAction: release == null ? _updater.dismiss : _updater.install,
      );
    }
    if (release == null) return null;
    return Notice(
      'Scribe ${release.version} is available.',
      key: const ValueKey('update-available'),
      tone: Tone.live,
      action: 'Update',
      onAction: _updater.install,
    );
  }

  void _about() => menuSheet(context, [
    if (_updater.enabled)
      MenuRow(
        'Check for updates',
        detail: _updater.installed == null
            ? null
            : 'This is Scribe ${_updater.installed}.',
        onTap: () {
          Navigator.pop(context);
          unawaited(_updater.check(manual: true));
        },
      ),
    MenuRow(
      'Open-source licences',
      onTap: () {
        Navigator.pop(context);
        showLicensePage(
          context: context,
          applicationName: 'Scribe',
          applicationLegalese: 'Scribe is licensed under GPL-3.0-or-later.',
        );
      },
    ),
  ]);

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([_link, _updater]),
    builder: (context, _) {
      final update = _updateNotice();
      final saved = _link.saved.hosts;
      final known = {for (final host in saved) host.key};
      final seen = {for (final item in _link.found ?? const []) item.host.key};
      final fresh = [
        for (final item in _link.found ?? const <FoundHost>[])
          if (!known.contains(item.host.key)) item,
      ];
      final ready = _link.storageReady;
      return Scaffold(
        body: SafeArea(
          // A column of rows, not a page: on an iPad it keeps a phone's
          // measure in the middle instead of stretching edge to edge.
          child: Center(
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 640),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Expanded(
                    child: RefreshIndicator(
                      color: Shade.text,
                      backgroundColor: Shade.raised,
                      onRefresh: _link.discover,
                      child: ListView(
                        physics: const AlwaysScrollableScrollPhysics(),
                        padding: const EdgeInsets.only(bottom: 24),
                        children: [
                          Padding(
                            padding: const EdgeInsets.fromLTRB(20, 20, 4, 4),
                            child: Row(
                              children: [
                                Expanded(
                                  child: Semantics(
                                    header: true,
                                    child: const Text(
                                      'Scribe',
                                      style: Face.display,
                                    ),
                                  ),
                                ),
                                IconButton(
                                  tooltip: 'About',
                                  onPressed: _about,
                                  icon: const GlyphIcon(Glyph.more),
                                ),
                              ],
                            ),
                          ),
                          ?update,
                          if (_link.error != null)
                            Notice(
                              _link.error!,
                              action: 'Dismiss',
                              onAction: () => _link.report(null),
                            ),
                          if (saved.isNotEmpty) ...[
                            const SectionLabel('Your computers'),
                            for (final (index, host) in saved.indexed)
                              RowTile(
                                first: index == 0,
                                title: host.label,
                                detail: DataText(host.endpoint),
                                leading: StatusDot(
                                  seen.contains(host.key)
                                      ? Shade.ok
                                      : Shade.quiet,
                                  hollow: !seen.contains(host.key),
                                ),
                                trailing: Text(
                                  host.tailnet ? 'Tailscale' : 'Local network',
                                  style: Face.tag,
                                ),
                                action: IconButton(
                                  tooltip: 'Options for ${host.label}',
                                  onPressed: () => _manage(host),
                                  icon: const GlyphIcon(Glyph.more, size: 20),
                                ),
                                onTap: ready ? () => _link.connect(host) : null,
                                onLongPress: () => _manage(host),
                              ),
                          ],
                          SectionLabel(
                            'On this network',
                            trailing: _link.searching
                                ? const Padding(
                                    padding: EdgeInsets.only(right: 12),
                                    child: Text('Searching', style: Face.tag),
                                  )
                                : IconButton(
                                    key: const ValueKey('discover-hosts'),
                                    tooltip: 'Search again',
                                    onPressed: _link.discover,
                                    icon: const GlyphIcon(
                                      Glyph.refresh,
                                      size: 18,
                                    ),
                                  ),
                          ),
                          for (final (index, item) in fresh.indexed)
                            RowTile(
                              first: index == 0,
                              title: item.name,
                              detail: DataText(item.host.endpoint),
                              leading: const StatusDot(Shade.live),
                              trailing: const Row(
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  Text('New', style: Face.tag),
                                  SizedBox(width: 8),
                                  GlyphIcon(
                                    Glyph.chevron,
                                    size: 16,
                                    color: Shade.quiet,
                                  ),
                                ],
                              ),
                              onTap: ready
                                  ? () => _link.connectTo(item.host)
                                  : null,
                            ),
                          if (fresh.isEmpty && !_link.searching)
                            Padding(
                              padding: const EdgeInsets.fromLTRB(20, 4, 20, 0),
                              child: Text(
                                saved.isEmpty
                                    ? 'No computers found yet. On your computer, open Scribe\'s settings, go to Remote and turn on local network access. Both devices need to be on the same network.'
                                    : 'No other computers found.',
                                style: Face.caption,
                              ),
                            ),
                          if (fresh.isNotEmpty)
                            const Padding(
                              padding: EdgeInsets.fromLTRB(20, 12, 20, 0),
                              child: Text(
                                'A new computer shows a fingerprint to compare before anything is sent.',
                                style: Face.caption,
                              ),
                            ),
                          const SectionLabel('No computer to hand'),
                          RowTile(
                            key: const ValueKey('demo-host'),
                            first: true,
                            title: demoHost.label,
                            detail: Text(
                              'Sample sessions inside this app. Nothing leaves $thisDevice.',
                              style: Face.caption,
                            ),
                            leading: const StatusDot(Shade.live, hollow: true),
                            trailing: const GlyphIcon(
                              Glyph.chevron,
                              size: 16,
                              color: Shade.quiet,
                            ),
                            onTap: () => _link.connect(demoHost),
                          ),
                          Padding(
                            padding: const EdgeInsets.fromLTRB(20, 32, 20, 0),
                            child: Text(
                              // An Android build that does not update itself
                              // was not made by a release, and could be passed
                              // around; an iPhone build cannot be.
                              _updater.enabled ||
                                      defaultTargetPlatform !=
                                          TargetPlatform.android
                                  ? 'Scribe ${_updater.installed ?? ''}'
                                  : 'Development build. Not for distribution.',
                              style: Face.data,
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                  const Divider(height: 1, thickness: 1),
                  Padding(
                    padding: const EdgeInsets.fromLTRB(16, 12, 16, 12),
                    child: FilledButton(
                      key: const ValueKey('add-host'),
                      onPressed: ready ? _add : null,
                      child: const Row(
                        mainAxisAlignment: MainAxisAlignment.center,
                        children: [
                          GlyphIcon(Glyph.plus, size: 18, color: Shade.ground),
                          SizedBox(width: 8),
                          // Wraps at the largest text sizes instead of overflowing.
                          Flexible(child: Text('Add a computer')),
                        ],
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      );
    },
  );
}

class _AddHostSheet extends StatefulWidget {
  const _AddHostSheet();

  @override
  State<_AddHostSheet> createState() => _AddHostSheetState();
}

class _AddHostSheetState extends State<_AddHostSheet> {
  final _address = TextEditingController();
  final _port = TextEditingController(text: '46062');
  bool _tailnet = false;
  bool _invalid = false;

  @override
  void dispose() {
    _address.dispose();
    _port.dispose();
    super.dispose();
  }

  void _method(bool tailnet) => setState(() {
    _tailnet = tailnet;
    _port.text = tailnet ? '46061' : '46062';
  });

  void _connect() {
    final host = Connection.parseHost(_address.text, _port.text, _tailnet);
    if (host == null) {
      setState(() => _invalid = true);
    } else {
      Navigator.pop(context, host);
    }
  }

  @override
  Widget build(BuildContext context) => SheetBody(
    title: 'Add a computer',
    message: 'Use the address shown in Scribe\'s Remote settings on your computer. No account or extra server is involved.',
    children: [
      Row(
        children: [
          for (final (tailnet, label) in const [
            (false, 'Local network'),
            (true, 'Tailscale'),
          ]) ...[
            if (tailnet) const SizedBox(width: 8),
            Expanded(
              child: Semantics(
                selected: _tailnet == tailnet,
                child: OutlinedButton(
                  style: OutlinedButton.styleFrom(
                    backgroundColor: _tailnet == tailnet ? Shade.wash : null,
                    foregroundColor: _tailnet == tailnet
                        ? Shade.text
                        : Shade.dim,
                    side: BorderSide(
                      color: _tailnet == tailnet ? Shade.text : Shade.edge,
                    ),
                  ),
                  onPressed: () => _method(tailnet),
                  child: Text(label),
                ),
              ),
            ),
          ],
        ],
      ),
      const SizedBox(height: 20),
      TextField(
        key: const ValueKey('host-address'),
        controller: _address,
        autocorrect: false,
        enableSuggestions: false,
        keyboardType: TextInputType.url,
        textInputAction: TextInputAction.next,
        style: Face.title.copyWith(fontFamily: monoFont, fontSize: 15),
        decoration: const InputDecoration(
          labelText: 'Hostname or IP address',
          floatingLabelBehavior: FloatingLabelBehavior.always,
        ),
      ),
      const SizedBox(height: 16),
      TextField(
        key: const ValueKey('host-port'),
        controller: _port,
        keyboardType: TextInputType.number,
        textInputAction: TextInputAction.go,
        onSubmitted: (_) => _connect(),
        style: Face.title.copyWith(fontFamily: monoFont, fontSize: 15),
        decoration: const InputDecoration(
          labelText: 'Port',
          floatingLabelBehavior: FloatingLabelBehavior.always,
        ),
      ),
      if (_invalid)
        Padding(
          padding: const EdgeInsets.only(top: 12),
          child: Semantics(
            liveRegion: true,
            child: Text(
              'Enter a hostname or IP address and a port from 1 to 65535.',
              style: Face.caption.copyWith(color: Shade.error),
            ),
          ),
        ),
      const SizedBox(height: 20),
      FilledButton(onPressed: _connect, child: const Text('Connect')),
    ],
  );
}

class _RenameSheet extends StatefulWidget {
  const _RenameSheet(this.host);
  final SavedHost host;

  @override
  State<_RenameSheet> createState() => _RenameSheetState();
}

class _RenameSheetState extends State<_RenameSheet> {
  late final _name = TextEditingController(text: widget.host.name ?? '');

  @override
  void dispose() {
    _name.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => SheetBody(
    title: 'Rename',
    message: 'A name only $thisDevice uses for ${widget.host.endpoint}.',
    children: [
      TextField(
        controller: _name,
        autofocus: true,
        maxLength: 64,
        textCapitalization: TextCapitalization.words,
        onSubmitted: (value) => Navigator.pop(context, value),
        decoration: InputDecoration(
          labelText: 'Name',
          hintText: widget.host.address,
          counterText: '',
          floatingLabelBehavior: FloatingLabelBehavior.always,
        ),
      ),
      const SizedBox(height: 20),
      FilledButton(
        onPressed: () => Navigator.pop(context, _name.text),
        child: const Text('Save'),
      ),
    ],
  );
}

/// The fingerprint in groups of four, four groups to a line, so two people
/// can read it across to each other.
String groupFingerprint(String fingerprint) {
  final groups = [
    for (var index = 0; index < fingerprint.length; index += 4)
      fingerprint.substring(index, (index + 4).clamp(0, fingerprint.length)),
  ];
  return [
    for (var index = 0; index < groups.length; index += 4)
      groups.skip(index).take(4).join(' '),
  ].join('\n');
}

/// Ask whether an unknown computer's identity is the expected one. Only an
/// explicit yes trusts it.
Future<bool> confirmHostSheet(
  BuildContext context,
  SavedHost host,
  String fingerprint,
) async =>
    await showModalBottomSheet<bool>(
      context: context,
      isScrollControlled: true,
      isDismissible: false,
      enableDrag: false,
      builder: (context) => PopScope(
        canPop: false,
        child: SheetBody(
          title: 'Is this your computer?',
          message:
              'On ${host.label}, open Scribe\'s settings and go to Remote. Continue only if the words beside "This device" there are these.',
          children: [
            Container(
              padding: const EdgeInsets.all(16),
              decoration: BoxDecoration(
                border: Border.all(color: Shade.edge),
                borderRadius: BorderRadius.circular(4),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  // The same six words the computer shows for itself, which
                  // can be compared at a glance or read aloud.
                  if (fingerprintWords(fingerprint: fingerprint)
                      case final words?) ...[
                    Text(
                      words,
                      key: const ValueKey('fingerprint-words'),
                      style: Face.data.copyWith(
                        fontSize: 17,
                        height: 1.5,
                        color: Shade.text,
                      ),
                    ),
                    const SizedBox(height: 12),
                    const Text('The full fingerprint', style: Face.caption),
                    const SizedBox(height: 4),
                  ],
                  Text(
                    groupFingerprint(fingerprint),
                    key: const ValueKey('fingerprint'),
                    semanticsLabel: fingerprint.split('').join(' '),
                    style: Face.data.copyWith(fontSize: 13, height: 1.6),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 12),
            SheetActions(
              cancel: 'Cancel',
              confirm: 'It matches',
              confirmKey: const ValueKey('trust-host'),
              onConfirm: () => Navigator.pop(context, true),
            ),
          ],
        ),
      ),
    ) ??
    false;
