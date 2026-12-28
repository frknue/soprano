import SopranoKit
import SwiftUI
import UIKit

enum Route: Hashable {
    case thread(String)
    case newThread
}

/// Navigation state, and the app's `soprano://` links:
/// `soprano://pair?link=<pairing link>`, `soprano://thread?id=<thread id>`, `soprano://new`.
@MainActor
@Observable
final class Router {
    var path: [Route] = []
    /// Selected thread on regular-width layouts (iPad split view).
    var selectedThreadID: String?
    var showsSettings = false
    var showsCommandPalette = false
    var showsNewThreadSheet = false

    func openThread(_ id: String, isRegularWidth: Bool = false) {
        if isRegularWidth {
            selectedThreadID = id
            showsNewThreadSheet = false
        } else {
            selectedThreadID = id
            path = [.thread(id)]
        }
    }

    func openNewThread(isRegularWidth: Bool = false) {
        if isRegularWidth {
            showsNewThreadSheet = true
        } else {
            path.append(.newThread)
        }
    }

    func handle(_ url: URL, model: AppModel, toasts: Toasts) {
        guard url.scheme == "soprano" else { return }
        let query = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? []
        switch url.host() {
        case "pair":
            guard let link = PairLink(url.absoluteString) else {
                toasts.show("That link holds no pairing code.", isError: true)
                return
            }
            Task {
                do {
                    try await model.pair(link, deviceName: Device.name)
                    path = []
                    selectedThreadID = nil
                    toasts.show("Paired with Soprano")
                } catch {
                    toasts.show(error.localizedDescription, isError: true)
                }
            }
        case "thread":
            if let id = query.first(where: { $0.name == "id" })?.value, model.session != nil {
                selectedThreadID = id
                path = [.thread(id)]
            }
        case "new":
            if model.session != nil {
                path = [.newThread]
            }
        default:
            break
        }
    }
}

enum Device {
    /// How this device is listed in Settings ▸ Mobile on the computer.
    @MainActor static var name: String { "\(UIDevice.current.model) (Soprano app)" }
}

/// Short messages over the screen: what failed, or that something worked.
@MainActor
@Observable
final class Toasts {
    struct Toast: Identifiable, Equatable {
        let id = UUID()
        let message: String
        let isError: Bool
    }

    private(set) var current: Toast?

    func show(_ message: String, isError: Bool = false) {
        let toast = Toast(message: message, isError: isError)
        current = toast
        Task {
            try? await Task.sleep(for: .seconds(isError ? 4 : 2))
            if current == toast { current = nil }
        }
    }

    /// `action` failed: "<action>: <reason>".
    func failed(_ action: String, _ error: Error) {
        show("\(action): \(error.localizedDescription)", isError: true)
    }
}
