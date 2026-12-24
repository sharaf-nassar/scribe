// What the app asks of the phone it runs on, written once. Pigeon turns this
// into the Dart caller and the Kotlin and Swift interfaces the two native
// sides must implement, so none of the three can drift from the others.
//
// Regenerate after any change here: dart run pigeon --input pigeons/device.dart
import 'package:pigeon/pigeon.dart';

@ConfigurePigeon(
  PigeonOptions(
    dartOut: 'lib/src/device.g.dart',
    dartPackageName: 'scribe_mobile',
    kotlinOut:
        'android/app/src/main/kotlin/dev/scribe/scribe_mobile/Device.g.kt',
    kotlinOptions: KotlinOptions(package: 'dev.scribe.scribe_mobile'),
    swiftOut: 'ios/Runner/Device.g.swift',
  ),
)
/// The most the saved state may weigh. Dart refuses more before asking, and
/// each phone refuses more again before storing.
const int maxStateBytes = 65536;

/// The saved state cannot be read until the phone is unlocked.
const String errorLocked = 'credential_unavailable';

/// The phone's protected storage failed.
const String errorStorage = 'storage_unavailable';

/// What is stored is not something this app wrote, or is too large.
const String errorInvalidState = 'invalid_state';

/// The phone could not search the local network.
const String errorDiscovery = 'discovery_unavailable';

/// The user has not allowed the app to see the local network.
const String errorDiscoveryDenied = 'discovery_denied';

/// An update is already being installed.
const String errorBusy = 'busy';

/// The update was not installed; the message says why.
const String errorInstallFailed = 'install_failed';

/// The user backed out of installing the update.
const String errorCancelled = 'cancelled';

/// A computer advertising Scribe on the local network. Only a hint: the app
/// verifies the computer's real fingerprint when it connects.
class HostAdvert {
  HostAdvert(this.name, this.address, this.port);

  /// The name the computer advertises.
  String name;

  /// A numeric address to dial: IPv4 when the computer has one, since a
  /// link-local IPv6 address cannot be dialled without its interface.
  String address;
  int port;
}

/// The installed app's version.
class AppVersion {
  AppVersion(this.name, this.code);

  /// As shown to people, such as 0.3.0.
  String name;

  /// The number that orders builds: a higher one is newer.
  int code;
}

/// Asked of every phone.
@HostApi()
abstract class DeviceApi {
  /// The state last saved, or null when there is none. It is kept where
  /// only this app on this unlocked phone can read it and no backup takes it.
  @asyncCallback
  Uint8List? loadState();

  /// Replace the saved state with at most [maxStateBytes] bytes.
  @asyncCallback
  void saveState(Uint8List state);

  /// Browse the local network for [serviceType] for [windowMs] and answer
  /// with at most [limit] computers that resolved to an address.
  @asyncCallback
  List<HostAdvert> discoverHosts(String serviceType, int windowMs, int limit);

  /// Whether a VPN that could carry a tailnet address is up. A hint asked
  /// before dialling one, so the app can say what to turn on.
  bool vpnActive();

  AppVersion appVersion();

  /// What the phone is called. A computer shows it when it asks its owner
  /// to approve this phone and beside what the phone has open. It may be
  /// empty where the phone tells an app nothing.
  String deviceName();
}

/// Asked only of Android, which lets an app install its own update. An
/// iPhone is updated by the App Store and never implements this.
@HostApi()
abstract class UpdateApi {
  /// Hand the downloaded package at [path] to the system as an update to
  /// this app. Answers only if it was not installed: a success replaces the
  /// running app.
  @asyncCallback
  void installUpdate(String path);
}
