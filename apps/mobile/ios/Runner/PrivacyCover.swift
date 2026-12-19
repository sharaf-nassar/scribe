import UIKit

/// Keeps terminal content out of the picture iOS takes of the app for the
/// app switcher, and off the screen while the screen is being recorded or
/// mirrored. iOS has no way to refuse a single screenshot, which Android does.
final class PrivacyCover {
  private var cover: UIView?
  private var background = false
  private var watching: [NSObjectProtocol] = []

  init() {
    // The picture is taken after the app is in the background, so covering
    // then is in time, and a system prompt over the app does not blank it.
    watch(UIScene.didEnterBackgroundNotification) { $0.background = true }
    watch(UIScene.willEnterForegroundNotification) { $0.background = false }
    // A recording may already be running when the app comes forward.
    watch(UIScene.didActivateNotification) { _ in }
    watch(UIScreen.capturedDidChangeNotification) { _ in }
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
    // shortcut: isCaptured is deprecated from the iOS 27 SDK, move to the
    // scene's sceneCaptureState when the app is built with Xcode 27.
    let hide = background || (window.windowScene?.screen.isCaptured ?? false)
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
}
