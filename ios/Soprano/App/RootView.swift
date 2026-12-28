import SopranoKit
import SwiftUI

/// Pairing until this device is paired, then the inbox (split view on iPad, stack on iPhone).
struct RootView: View {
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(Toasts.self) private var toasts
    @Environment(\.horizontalSizeClass) private var sizeClass
    @State private var readAloud = ReadAloud()
    @State private var selectedTab = AppTab.agents

    enum AppTab: Hashable {
        case agents, usage, automations, preview
    }

    private var isRegular: Bool { sizeClass == .regular }

    private var needsYouCount: Int {
        model.snapshot?.threads.filter { $0.section == InboxSection.needsYou.rawValue }.count ?? 0
    }

    var body: some View {
        @Bindable var router = router
        let palette = Palette(model.theme)
        Group {
            if model.session == nil {
                PairView()
            } else {
                TabView(selection: $selectedTab) {
                    agentsRoot(palette: palette)
                        .tabItem { Label("Agents", systemImage: "bubble.left.and.text.bubble.right") }
                        .badge(needsYouCount)
                        .tag(AppTab.agents)

                    UsageView()
                        .tabItem { Label("Usage", systemImage: "chart.bar") }
                        .tag(AppTab.usage)

                    AutomationsView()
                        .tabItem { Label("Automations", systemImage: "clock.badge.checkmark") }
                        .tag(AppTab.automations)

                    PreviewView()
                        .tabItem { Label("Preview", systemImage: "safari") }
                        .tag(AppTab.preview)
                }
            }
        }
        .sheet(isPresented: $router.showsSettings) { SettingsView().environment(\.palette, palette) }
        .sheet(isPresented: $router.showsCommandPalette) { CommandPaletteView().environment(\.palette, palette) }
        .overlay(alignment: .top) {
            if model.session != nil {
                ConnectionBanner(status: model.connection)
            }
        }
        .overlay(alignment: .top) { ToastView(toast: toasts.current) }
        .background { keyboardShortcuts }
        .environment(\.palette, palette)
        .environment(readAloud)
        .tint(palette.accent)
        .preferredColorScheme(palette.dark ? .dark : .light)
        .onChange(of: model.session == nil) { _, unpaired in
            if unpaired {
                router.path = []
                router.selectedThreadID = nil
                selectedTab = .agents
                readAloud.stop()
            }
        }
    }

    @ViewBuilder
    private func agentsRoot(palette: Palette) -> some View {
        @Bindable var router = router
        if isRegular {
            NavigationSplitView {
                InboxView(isRegularWidth: true)
            } detail: {
                NavigationStack {
                    if let threadID = router.selectedThreadID {
                        ThreadView(threadID: threadID).id(threadID)
                    } else {
                        Placeholder(
                            systemImage: "bubble.left.and.text.bubble.right",
                            message: "Select a thread or press ⌘N to start a new one."
                        )
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(palette.background.ignoresSafeArea())
                    }
                }
            }
            .sheet(isPresented: $router.showsNewThreadSheet) {
                NavigationStack {
                    NewThreadView(isSheet: true)
                }
                .environment(\.palette, palette)
            }
        } else {
            NavigationStack(path: $router.path) {
                InboxView(isRegularWidth: false)
                    .navigationDestination(for: Route.self) { route in
                        switch route {
                        case .thread(let id): ThreadView(threadID: id)
                        case .newThread: NewThreadView(isSheet: false)
                        }
                    }
            }
        }
    }

    /// Hidden keyboard shortcut triggers for iPad / Bluetooth keyboards.
    @ViewBuilder
    private var keyboardShortcuts: some View {
        if model.session != nil {
            Group {
                Button("") { router.showsCommandPalette = true }
                    .keyboardShortcut("k", modifiers: .command)
                Button("") { router.openNewThread(isRegularWidth: isRegular) }
                    .keyboardShortcut("n", modifiers: .command)
                Button("") { router.showsSettings = true }
                    .keyboardShortcut(",", modifiers: .command)
                Button("") { Task { await model.reloadSnapshot() } }
                    .keyboardShortcut("r", modifiers: .command)
            }
            .frame(width: 0, height: 0)
            .opacity(0)
            .accessibilityHidden(true)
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
