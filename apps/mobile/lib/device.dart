import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import 'src/device.g.dart';

export 'src/device.g.dart';

/// The phone the app runs on. What it can be asked is written once in
/// pigeons/device.dart; Android and iPhone each answer in their own way.
/// Tests stand their own in.
DeviceApi device = DeviceApi();

/// Android's installer for the app's own updates. An iPhone has none.
UpdateApi installer = UpdateApi();

/// What to call this device in a sentence: "this phone", or "this iPad" on
/// one, where the app is the same and "phone" would be wrong.
String get thisDevice {
  final view = WidgetsBinding.instance.platformDispatcher.views.first;
  final wide = view.physicalSize.shortestSide / view.devicePixelRatio >= 600;
  if (!wide) return 'this phone';
  return defaultTargetPlatform == TargetPlatform.iOS
      ? 'this iPad'
      : 'this tablet';
}

/// The Bonjour service a computer running Scribe advertises.
const scribeService = '_scribe._tcp';

/// What to tell the user when the phone refuses. The phone answers with a
/// code alone, so Android and iPhone cannot word one failure two ways.
String deviceProblem(PlatformException failure) => switch (failure.code) {
  errorLocked => 'Unlock this device or reset its Scribe pairing.',
  errorStorage => 'Device credential storage is unavailable.',
  errorInvalidState => 'Saved device state is invalid or too large.',
  errorDiscovery => 'Local network discovery is unavailable.',
  errorDiscoveryDenied =>
    'Allow Scribe to use the local network in Settings to find computers.',
  _ => failure.message ?? 'This device could not do that.',
};
