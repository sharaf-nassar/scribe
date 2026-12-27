import Flutter
import Foundation
import Network
import Security
import UIKit

/// The iPhone's answers to what the app asks of a phone. The questions, their
/// limits and the error codes are written once in pigeons/device.dart, which
/// generates the protocol implemented here; what a failure says to the user
/// is decided in Dart.
final class Device: DeviceApi {
  private let storage = DispatchQueue(label: "scribe.state")

  /// The one Keychain item the saved state lives in.
  private let item: [String: Any] = [
    kSecClass as String: kSecClassGenericPassword,
    kSecAttrService as String: "scribe-mobile-state-v1",
    kSecAttrAccount as String: "state",
    kSecAttrSynchronizable as String: false,
  ]

  init() {
    storage.async { self.forgetEarlierInstall() }
  }

  // MARK: Saved state

  func loadState(completion: @escaping (Result<FlutterStandardTypedData?, Error>) -> Void) {
    stored(completion) {
      var query = self.item
      query[kSecReturnData as String] = true
      query[kSecMatchLimit as String] = kSecMatchLimitOne
      var found: CFTypeRef?
      let status = SecItemCopyMatching(query as CFDictionary, &found)
      if status == errSecItemNotFound { return nil }
      try Device.check(status)
      guard let data = found as? Data, Int64(data.count) <= maxStateBytes else {
        throw PigeonError(code: errorInvalidState, message: nil, details: nil)
      }
      return FlutterStandardTypedData(bytes: data)
    }
  }

  func saveState(
    state: FlutterStandardTypedData, completion: @escaping (Result<Void, Error>) -> Void
  ) {
    stored(completion) {
      guard Int64(state.data.count) <= maxStateBytes else {
        throw PigeonError(code: errorInvalidState, message: nil, details: nil)
      }
      // Readable only while this iPhone is unlocked, and never carried to
      // another device by a backup or by iCloud.
      let value: [String: Any] = [
        kSecValueData as String: state.data,
        kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
      ]
      var status = SecItemUpdate(self.item as CFDictionary, value as CFDictionary)
      if status == errSecItemNotFound {
        status = SecItemAdd(self.item.merging(value) { _, new in new } as CFDictionary, nil)
      }
      try Device.check(status)
    }
  }

  private static func check(_ status: OSStatus) throws {
    if status == errSecSuccess { return }
    // A locked iPhone refuses to hand the item over.
    let code = status == errSecInteractionNotAllowed ? errorLocked : errorStorage
    throw PigeonError(code: code, message: nil, details: nil)
  }

  /// Run one storage request off the main thread and answer it on it.
  private func stored<T>(
    _ completion: @escaping (Result<T, Error>) -> Void, _ work: @escaping () throws -> T
  ) {
    storage.async {
      let answer = Result<T, Error>(catching: work)
      DispatchQueue.main.async { completion(answer) }
    }
  }

  /// Deleting an app leaves its Keychain items behind, so a copy installed
  /// later would find the identity of the one before it. Android forgets on
  /// uninstall; a file that is deleted with the app lets this do the same.
  private func forgetEarlierInstall() {
    let files = FileManager.default
    guard let folder = files.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
    else { return }
    let marker = folder.appendingPathComponent("scribe-installed")
    if files.fileExists(atPath: marker.path) { return }
    try? files.createDirectory(at: folder, withIntermediateDirectories: true)
    // Only once the marker is written: failing to write it must not cost
    // the saved identity on every launch.
    if files.createFile(atPath: marker.path, contents: nil) {
      SecItemDelete(item as CFDictionary)
    }
  }

  // MARK: Local network

  func discoverHosts(
    serviceType: String, windowMs: Int64, limit: Int64,
    completion: @escaping (Result<[HostAdvert], Error>) -> Void
  ) {
    Search(type: serviceType, windowMs: Int(windowMs), limit: Int(limit), done: completion).start()
  }

  /// Whether a tunnel holding a tailnet address is up. iOS always has tunnel
  /// interfaces of its own, so the address is what tells a tailnet apart.
  func vpnActive() throws -> Bool {
    var list: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&list) == 0, let first = list else { return false }
    defer { freeifaddrs(list) }
    for entry in sequence(first: first, next: { $0.pointee.ifa_next }) {
      let interface = entry.pointee
      if let address = interface.ifa_addr,
        interface.ifa_flags & UInt32(IFF_UP) != 0,
        String(cString: interface.ifa_name).hasPrefix("utun"),
        isTailnet(address)
      {
        return true
      }
    }
    return false
  }

  /// Whether Tailscale hands this address out: 100.64.0.0/10, or
  /// fd7a:115c:a1e0::/48, the only one in a tailnet with IPv4 turned off.
  private func isTailnet(_ address: UnsafeMutablePointer<sockaddr>) -> Bool {
    switch Int32(address.pointee.sa_family) {
    case AF_INET:
      let ip = address.withMemoryRebound(to: sockaddr_in.self, capacity: 1) {
        UInt32(bigEndian: $0.pointee.sin_addr.s_addr)
      }
      return ip & 0xFFC0_0000 == 0x6440_0000
    case AF_INET6:
      let ip = address.withMemoryRebound(to: sockaddr_in6.self, capacity: 1) {
        $0.pointee.sin6_addr
      }
      return withUnsafeBytes(of: ip) { $0.starts(with: [0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0]) }
    default:
      return false
    }
  }

  func appVersion() throws -> AppVersion {
    let info = Bundle.main.infoDictionary
    return AppVersion(
      name: info?["CFBundleShortVersionString"] as? String ?? "",
      code: Int64(info?["CFBundleVersion"] as? String ?? "") ?? 0)
  }

  /// From iOS 16 an app is told only the kind of device, "iPhone", not the
  /// name its owner gave it, unless Apple grants an entitlement to read it.
  func deviceName() throws -> String {
    UIDevice.current.name
  }
}

/// One search of the local network for computers advertising a service. It
/// keeps itself alive through its own callbacks until it answers.
private final class Search {
  /// kDNSServiceErr_PolicyDenied: the user has not allowed the local network.
  private static let denied: Int32 = -65570

  private let browser: NWBrowser
  private let windowMs: Int
  private let limit: Int
  private var done: ((Result<[HostAdvert], Error>) -> Void)?
  private var resolving: [NWConnection] = []
  private var seen = Set<NWEndpoint>()
  private var found: [HostAdvert] = []
  private var listening = false

  init(
    type: String, windowMs: Int, limit: Int,
    done: @escaping (Result<[HostAdvert], Error>) -> Void
  ) {
    browser = NWBrowser(for: .bonjour(type: type, domain: nil), using: .tcp)
    self.windowMs = windowMs
    self.limit = limit
    self.done = done
  }

  func start() {
    browser.stateUpdateHandler = { state in
      switch state {
      case .ready:
        // The window opens once the search is running, not while iOS is
        // still deciding whether it may.
        if !self.listening {
          self.listening = true
          self.finish(after: self.windowMs)
        }
      case .waiting(let error):
        if case .dns(let code) = error, code == Search.denied {
          self.finish(.failure(PigeonError(code: errorDiscoveryDenied, message: nil, details: nil)))
        }
      case .failed:
        self.finish(.failure(PigeonError(code: errorDiscovery, message: nil, details: nil)))
      default:
        break
      }
    }
    browser.browseResultsChangedHandler = { results, _ in self.resolve(results) }
    browser.start(queue: .main)
    // Answer even if the search never starts, as while iOS asks the user.
    finish(after: windowMs + 10_000)
  }

  /// Turn what was found into addresses. A UDP connection to a service
  /// resolves it without sending the computer anything.
  private func resolve(_ results: Set<NWBrowser.Result>) {
    for result in results {
      guard done != nil, resolving.count < limit, seen.insert(result.endpoint).inserted,
        case .service(let name, _, _, _) = result.endpoint
      else { continue }
      let parameters = NWParameters.udp
      // A link-local IPv6 address cannot be dialled without its interface.
      if let ip = parameters.defaultProtocolStack.internetProtocol as? NWProtocolIP.Options {
        ip.version = .v4
      }
      let connection = NWConnection(to: result.endpoint, using: parameters)
      resolving.append(connection)
      connection.stateUpdateHandler = { state in
        guard case .ready = state else { return }
        if case .hostPort(let host, let port)? = connection.currentPath?.remoteEndpoint,
          case .ipv4(let address) = host
        {
          let dotted = address.rawValue.map { String($0) }.joined(separator: ".")
          self.found.append(HostAdvert(name: name, address: dotted, port: Int64(port.rawValue)))
        }
        connection.cancel()
      }
      connection.start(queue: .main)
    }
  }

  private func finish(after milliseconds: Int) {
    DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(milliseconds)) {
      self.finish(.success(self.found))
    }
  }

  private func finish(_ answer: Result<[HostAdvert], Error>) {
    guard let done = done else { return }
    self.done = nil
    // The callbacks hold this search; dropping them lets it go.
    browser.stateUpdateHandler = nil
    browser.browseResultsChangedHandler = nil
    browser.cancel()
    for connection in resolving {
      connection.stateUpdateHandler = nil
      connection.cancel()
    }
    resolving = []
    done(answer)
  }
}
