import SopranoKit
import SwiftUI

/// Pairing until this phone is paired, then the inbox and what it leads to.
struct RootView: View {
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(Toasts.self) private var toasts

    var body: some View {
        @Bindable var router = router
        let palette = Palette(model.theme)
        Group {
            if model.session == nil {
                PairView()
            } else {
                NavigationStack(path: $router.path) {
                    InboxView()
                        .navigationDestination(for: Route.self) { route in
                            switch route {
                            case .thread(let id): ThreadView(threadID: id)
                            case .newThread: NewThreadView()
                            }
                        }
                }
                .sheet(isPresented: $router.showsSettings) { SettingsView() }
                .overlay(alignment: .top) { ConnectionBanner(status: model.connection) }
            }
        }
        .overlay(alignment: .top) { ToastView(toast: toasts.current) }
        .environment(\.palette, palette)
        .tint(palette.accent)
        .preferredColorScheme(palette.dark ? .dark : .light)
        .onChange(of: model.session == nil) { _, unpaired in
            if unpaired { router.path = [] }
        }
    }
}

/// "Reconnecting…", shown only after a short grace period so quick reconnects stay invisible.
struct ConnectionBanner: View {
    let status: LiveConnection.Status
    @State private var visible = false
    @Environment(\.palette) private var palette
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Group {
            if visible {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("Reconnecting…").font(.footnote.weight(.medium))
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
                .background(palette.popover, in: Capsule())
                .overlay(Capsule().strokeBorder(palette.border))
                .foregroundStyle(palette.foreground)
                .transition(.opacity)
                .accessibilityAddTraits(.updatesFrequently)
            }
        }
        .animation(reduceMotion ? nil : .easeOut(duration: 0.15), value: visible)
        .task(id: status) {
            guard status != .open else {
                visible = false
                return
            }
            try? await Task.sleep(for: .milliseconds(1500))
            if !Task.isCancelled { visible = true }
        }
    }
}

struct ToastView: View {
    let toast: Toasts.Toast?
    @Environment(\.palette) private var palette
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Group {
            if let toast {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Image(systemName: toast.isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                        .foregroundStyle(toast.isError ? palette.failed : palette.done)
                    Text(toast.message)
                        .font(.subheadline)
                        .foregroundStyle(palette.foreground)
                        .multilineTextAlignment(.leading)
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
                .background(palette.popover, in: RoundedRectangle(cornerRadius: 14))
                .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(palette.border))
                .shadow(color: .black.opacity(0.2), radius: 12, y: 4)
                .padding(.horizontal, 16)
                .padding(.top, 8)
                .transition(.opacity)
                .id(toast.id)
                .accessibilityAddTraits(.isStaticText)
            }
        }
        .animation(reduceMotion ? nil : .easeOut(duration: 0.15), value: toast)
    }
}
