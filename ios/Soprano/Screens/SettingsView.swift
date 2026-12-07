import SopranoKit
import SwiftUI

/// The computer this phone is paired with, and unpairing.
struct SettingsView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var confirmsUnpair = false
    @State private var pairsAnother = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    LabeledContent("Computer", value: model.snapshot?.hostName ?? model.session?.hostName ?? "–")
                    LabeledContent("Address", value: model.session?.server.absoluteString ?? "–")
                        .textSelection(.enabled)
                    LabeledContent("Connection") {
                        HStack(spacing: 6) {
                            ConnectionDot(status: model.connection)
                            Text(ConnectionDot(status: model.connection).label)
                        }
                    }
                } header: {
                    Text("Paired with").textCase(nil)
                }
                .listRowBackground(palette.popover)

                Section {
                    Button("Pair with another computer") { pairsAnother = true }
                    Button("Unpair this iPhone", role: .destructive) { confirmsUnpair = true }
                } footer: {
                    Text("The computer lists this iPhone in Settings ▸ Mobile until you revoke it there.")
                }
                .listRowBackground(palette.popover)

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
            .confirmationDialog("Unpair this iPhone?", isPresented: $confirmsUnpair, titleVisibility: .visible) {
                Button("Unpair", role: .destructive) {
                    dismiss()
                    model.unpair()
                }
            } message: {
                Text("You can pair again with a new code from Settings ▸ Mobile in Soprano.")
            }
            .sheet(isPresented: $pairsAnother) {
                PairView()
                    .environment(\.palette, palette)
                    .onChange(of: model.session) { dismiss() }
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
