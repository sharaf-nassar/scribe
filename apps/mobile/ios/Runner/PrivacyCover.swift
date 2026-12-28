import UIKit

/// Keeps terminal content out of the picture iOS takes of the app for the
/// app switcher, and off the screen while the screen is being recorded or
/// mirrored. iOS has no way to refuse a single screenshot, which Android does.
final class PrivacyCover {
  private var cover: UIView?
  private var background = false
  private var watching: [NSObjectProtocol] = []
  /// The scene whose capture state is followed, from iOS 17 on.
  private weak var followed: UIWindowScene?

  init() {
    // The picture is taken after the app is in the background, so covering
    // then is in time, and a system prompt over the app does not blank it.
    watch(UIScene.didEnterBackgroundNotification) { $0.background = true }
    watch(UIScene.willEnterForegroundNotification) { $0.background = false }
    // A recording may already be running when the app comes forward.
    watch(UIScene.didActivateNotification) { _ in }
    if #unavailable(iOS 17.0) {
      watch(UIScreen.capturedDidChangeNotification) { _ in }
    }
  }

  private func watch(_ name: Notification.Name, _ change: @escaping (PrivacyCover) -> Void) {
    let center = NotificationCenter.default
    watching.append(
      center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
        guard let self = self else { return }
        change(self)
        self.update()
      })
  }

  private func update() {
    let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
    guard let window = scenes.flatMap({ $0.windows }).first else { return }
    let hide = background || (window.windowScene.map(captured) ?? false)
    if hide, cover == nil {
      let view = UIView(frame: window.bounds)
      view.backgroundColor = UIColor(red: 16 / 255, green: 18 / 255, blue: 22 / 255, alpha: 1)
      view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
      window.addSubview(view)
      cover = view
    } else if !hide {
      cover?.removeFromSuperview()
      cover = nil
    }
  }

  /// Whether the scene is being recorded or mirrored. iOS 17 moved this from
  /// the screen, whose own flag is deprecated, to the scene.
  private func captured(_ scene: UIWindowScene) -> Bool {
    guard #available(iOS 17.0, *) else { return scene.screen.isCaptured }
    if followed !== scene {
      followed = scene
      scene.registerForTraitChanges([UITraitSceneCaptureState.self]) {
        [weak self] (_: UIWindowScene, _: UITraitCollection) in
        self?.update()
      }
    }
    return scene.traitCollection.sceneCaptureState == .active
  }
}
