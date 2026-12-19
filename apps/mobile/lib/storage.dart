import 'dart:convert';

import 'package:flutter/services.dart';

import 'device.dart';
import 'src/rust/api/simple.dart';

class SavedHost {
  const SavedHost({
    required this.address,
    required this.port,
    required this.tailnet,
    this.pin,
    this.name,
  });
  final String address;
  final int port;
  final bool tailnet;
  final String? pin;

  /// What the user calls this computer. Display only, never a trust key.
  final String? name;
  String get key => '${tailnet ? 'tailnet' : 'lan'}:$address:$port';
  String get label => name ?? address;
  String get endpoint => '$address:$port';
  SavedHost withPin(String value) => SavedHost(
    address: address,
    port: port,
    tailnet: tailnet,
    pin: value,
    name: name,
  );
  SavedHost withName(String? value) => SavedHost(
    address: address,
    port: port,
    tailnet: tailnet,
    pin: pin,
    name: value,
  );

  /// A display name trimmed to what a row can show, or null when empty.
  static String? cleanName(String value) {
    final name = value.replaceAll(RegExp(r'\s+'), ' ').trim();
    if (name.isEmpty) return null;
    return name.length > 64 ? name.substring(0, 64) : name;
  }

  Map<String, Object?> toJson() => {
    'address': address,
    'port': port,
    'tailnet': tailnet,
    'pin': pin,
    if (name != null) 'name': name,
  };

  factory SavedHost.fromJson(Map<String, dynamic> value) {
    final address = value['address'];
    final port = value['port'];
    final tailnet = value['tailnet'];
    final pin = value['pin'];
    final name = value['name'];
    if (address is! String ||
        address.isEmpty ||
        address.length > 253 ||
        port is! int ||
        port < 1 ||
        port > 65535 ||
        tailnet is! bool ||
        (pin != null &&
            (pin is! String || !RegExp(r'^[0-9a-f]{64}$').hasMatch(pin))) ||
        (name != null &&
            (name is! String || name.isEmpty || name.length > 64))) {
      throw const FormatException('Saved host data is invalid.');
    }
    return SavedHost(
      address: address,
      port: port,
      tailnet: tailnet,
      pin: pin as String?,
      name: name as String?,
    );
  }
}

/// The phone keeps this entire payload where only this app can read it, only
/// while unlocked, and no backup takes it: a Keystore-sealed file on Android,
/// a Keychain item on iPhone. No terminal content or pending input is
/// persisted here.
class SavedState {
  Credential? credential;
  List<SavedHost> hosts = [];

  Future<void> load() async {
    final bytes = await device.loadState();
    if (bytes == null) return;
    final value = jsonDecode(utf8.decode(bytes));
    if (value is! Map<String, dynamic> ||
        value['version'] != 1 ||
        value['hosts'] is! List) {
      throw const FormatException('Saved Scribe state is invalid.');
    }
    final entries = value['hosts'] as List;
    if (entries.length > 32 ||
        entries.any((item) => item is! Map<String, dynamic>)) {
      throw const FormatException('Saved host list is invalid.');
    }
    final restored = entries
        .map((item) => SavedHost.fromJson(item as Map<String, dynamic>))
        .toList();
    final identity = value['credential'];
    Credential? restoredCredential;
    if (identity != null) {
      if (identity is! Map<String, dynamic> ||
          identity['certificate'] is! String ||
          identity['key'] is! String) {
        throw const FormatException('Saved device identity is invalid.');
      }
      final cert = base64Decode(identity['certificate'] as String);
      final key = base64Decode(identity['key'] as String);
      if (cert.isEmpty ||
          cert.length > 8192 ||
          key.isEmpty ||
          key.length > 8192) {
        throw const FormatException(
          'Saved device identity exceeds its bounds.',
        );
      }
      restoredCredential = Credential(certificate: cert, privateKey: key);
    }
    hosts = restored;
    credential = restoredCredential;
  }

  Future<void> save() async {
    final identity = credential;
    final bytes = utf8.encode(
      jsonEncode({
        'version': 1,
        'hosts': hosts.map((host) => host.toJson()).toList(),
        'credential': identity == null
            ? null
            : {
                'certificate': base64Encode(identity.certificate),
                'key': base64Encode(identity.privateKey),
              },
      }),
    );
    if (bytes.length > maxStateBytes) {
      throw const FormatException('Saved host data is too large.');
    }
    await device.saveState(Uint8List.fromList(bytes));
  }

  /// Whether a saved computer is already trusted by this key, at any address.
  bool knows(String pin) => hosts.any((item) => item.pin == pin);

  Future<void> remember(SavedHost host) async {
    if (!hosts.any((item) => item.key == host.key) && hosts.length >= 32) {
      throw const FormatException('Remove a saved host before adding another.');
    }
    await _replaceHosts([...hosts.where((item) => item.key != host.key), host]);
  }

  Future<void> forget(SavedHost host) =>
      _replaceHosts(hosts.where((item) => item.key != host.key).toList());

  Future<void> _replaceHosts(List<SavedHost> next) async {
    final previous = hosts;
    hosts = next;
    var committed = false;
    try {
      await save();
      committed = true;
    } finally {
      if (!committed) hosts = previous;
    }
  }
}
