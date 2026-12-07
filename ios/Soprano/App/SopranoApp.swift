import Network
import SopranoKit
import SwiftUI

@main
struct SopranoApp: App {
    @State private var model = AppModel(store: KeychainSessionStore())
    @State private var router = Router()
    @State private var toasts = Toasts()
    @Environment(\.scenePhase) private var scenePhase
    private let network = NetworkWatcher()

    var body: some Scene {
        WindowGroup {
            RootView()
                .environment(model)
                .environment(router)
                .environment(toasts)
                .onOpenURL { url in router.handle(url, model: model, toasts: toasts) }
                .task { await network.watch { model.resume() } }
                #if DEBUG
                    // `-SopranoOpenURL soprano://…` at launch: drive a Debug build from
                    // `xcrun simctl launch` without the system's "Open in Soprano?" prompt.
                    .task {
                        if let link = UserDefaults.standard.string(forKey: "SopranoOpenURL"), let url = URL(string: link) {
                            router.handle(url, model: model, toasts: toasts)
                        }
                    }
                #endif
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active { model.resume() }
        }
    }
}

/// Calls back when the network comes back or changes, so a dead connection is retried at once.
final class NetworkWatcher: Sendable {
    func watch(_ changed: @escaping @MainActor () -> Void) async {
        let monitor = NWPathMonitor()
        let paths = AsyncStream<NWPath.Status> { continuation in
            monitor.pathUpdateHandler = { continuation.yield($0.status) }
            continuation.onTermination = { _ in monitor.cancel() }
            monitor.start(queue: DispatchQueue(label: "soprano.network"))
        }
        var first = true
        for await status in paths where status == .satisfied {
            if first {
                first = false
                continue
            }
            await changed()
        }
    }
}
