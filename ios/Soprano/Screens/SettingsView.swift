import SopranoKit
import SwiftUI

/// Paired computers (multi-host switching, adding, unpairing) and app version.
struct SettingsView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var sessionToRemove: PairedSession?
    @State private var addsAnother = false

    var body: some View {
        NavigationStack {
            Form {
                if let current = model.session {
                    Section {
                        LabeledContent("Computer", value: model.snapshot?.hostName ?? current.displayName)
                        LabeledContent("Address", value: current.server.absoluteString)
                            .textSelection(.enabled)
                        LabeledContent("Connection") {
                            HStack(spacing: 6) {
                                ConnectionDot(status: model.connection)
                                Text(ConnectionDot(status: model.connection).label)
                            }
                        }
                    } header: {
                        Text("Active computer").textCase(nil)
                    }
                    .listRowBackground(palette.popover)
                }

                Section {
                    ForEach(model.sessions) { host in
                        let isActive = host.id == model.session?.id
                        Button {
                            model.switchSession(host)
                        } label: {
                            HStack(spacing: 10) {
                                Image(systemName: "desktopcomputer")
                                    .foregroundStyle(isActive ? palette.accent : palette.dim)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(host.displayName)
                                        .foregroundStyle(palette.foreground)
                                    Text(host.server.host() ?? host.server.absoluteString)
                                        .font(.caption)
                                        .foregroundStyle(palette.muted)
                                }
                                Spacer()
                                if isActive {
                                    Image(systemName: "checkmark")
                                        .foregroundStyle(palette.accent)
                                        .fontWeight(.semibold)
                                }
                            }
                        }
                        .swipeActions(edge: .trailing) {
                            Button("Unpair", role: .destructive) {
                                sessionToRemove = host
                            }
                        }
                    }
                    Button {
                        addsAnother = true
                    } label: {
                        Label("Add another computer", systemImage: "plus.circle")
                    }
                } header: {
                    Text("Paired computers").textCase(nil)
                } footer: {
                    Text("Swipe left on a computer to unpair it from this device. Revoke it in Settings ▸ Mobile on the computer too.")
                }
                .listRowBackground(palette.popover)

                if let current = model.session {
                    Section {
                        Button("Unpair \(current.displayName)", role: .destructive) {
                            sessionToRemove = current
                        }
                    }
                    .listRowBackground(palette.popover)
                }

                Section {
                    LabeledContent("Version", value: Self.version)
                }
                .listRowBackground(palette.popover)
            }
            .scrollContentBackground(.hidden)
            .background(palette.background.ignoresSafeArea())
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .confirmationDialog(
                "Unpair \(sessionToRemove?.displayName ?? "computer")?",
                isPresented: Binding(
                    get: { sessionToRemove != nil },
                    set: { if !$0 { sessionToRemove = nil } }
                ),
                titleVisibility: .visible
            ) {
                Button("Unpair", role: .destructive) {
                    if let target = sessionToRemove {
                        let removingLast = model.sessions.count <= 1
                        model.removeSession(target)
                        sessionToRemove = nil
                        if removingLast { dismiss() }
                    }
                }
            } message: {
                Text("You can pair again with a new code from Settings ▸ Mobile in Soprano.")
            }
            .sheet(isPresented: $addsAnother) {
                NavigationStack {
                    PairView()
                        .toolbar {
                            ToolbarItem(placement: .cancellationAction) {
                                Button("Cancel") { addsAnother = false }
                            }
                        }
                }
                .environment(\.palette, palette)
                .onChange(of: model.session?.id) { _, _ in addsAnother = false }
            }
        }
    }

    static var version: String {
        let info = Bundle.main.infoDictionary
        let version = info?["CFBundleShortVersionString"] as? String ?? "?"
        let build = info?["CFBundleVersion"] as? String ?? "?"
        return "\(version) (\(build))"
    }
}
