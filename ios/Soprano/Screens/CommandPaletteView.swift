import SopranoKit
import SwiftUI

/// Quick switcher & action launcher (⌘K on hardware keyboards or via toolbar).
struct CommandPaletteView: View {
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var query = ""
    @FocusState private var focused: Bool

    var body: some View {
        NavigationStack {
            List {
                let needle = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                let threads = (model.snapshot?.threads ?? []).filter { needle.isEmpty || $0.matches(needle) }

                Section("Actions") {
                    Button {
                        dismiss()
                        router.openNewThread()
                    } label: {
                        Label("New thread", systemImage: "square.and.pencil")
                    }
                    Button {
                        dismiss()
                        Task { await model.reloadSnapshot() }
                    } label: {
                        Label("Refresh agents", systemImage: "arrow.clockwise")
                    }
                    Button {
                        dismiss()
                        router.showsSettings = true
                    } label: {
                        Label("Settings & hosts", systemImage: "gearshape")
                    }
                }
                .listRowBackground(palette.popover)

                if model.sessions.count > 1 {
                    Section("Switch computer") {
                        ForEach(model.sessions) { host in
                            Button {
                                model.switchSession(host)
                                dismiss()
                            } label: {
                                HStack {
                                    Label(host.displayName, systemImage: "desktopcomputer")
                                    Spacer()
                                    if host.id == model.session?.id {
                                        Image(systemName: "checkmark").foregroundStyle(palette.accent)
                                    }
                                }
                            }
                        }
                    }
                    .listRowBackground(palette.popover)
                }

                if !threads.isEmpty {
                    Section("Threads") {
                        ForEach(threads) { thread in
                            Button {
                                dismiss()
                                router.openThread(thread.id)
                            } label: {
                                HStack(spacing: 8) {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(thread.title.isEmpty ? "New thread" : thread.title)
                                            .foregroundStyle(palette.foreground)
                                            .lineLimit(1)
                                        Text("\(thread.project) · \(thread.profileName)")
                                            .font(.caption)
                                            .foregroundStyle(palette.muted)
                                            .lineLimit(1)
                                    }
                                    Spacer()
                                    if let pill = thread.pill { StatusPill(pill: pill) }
                                }
                            }
                        }
                    }
                    .listRowBackground(palette.popover)
                }
            }
            .scrollContentBackground(.hidden)
            .background(palette.background.ignoresSafeArea())
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Jump to thread or action…")
            .navigationTitle("Quick Jump")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close") { dismiss() }
                }
            }
        }
    }
}
