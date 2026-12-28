import SopranoKit
import SwiftUI

/// Cross-agent handoff sheet: switch the current chat thread to another agent/provider while
/// keeping earlier turns and passing a handoff summary.
struct HandoffSheet: View {
    let threadID: String
    let currentProfileID: String
    @Environment(AppModel.self) private var model
    @Environment(Toasts.self) private var toasts
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var selectedProfile = ""
    @State private var selectedModel = ""
    @State private var modelOptionID: String?
    @State private var busy = false

    private var profiles: [AgentProfile] {
        model.snapshot?.agents ?? []
    }

    private var activeProfile: AgentProfile? {
        profiles.first { $0.id == selectedProfile }
    }

    private var modelOption: ConfigOption? {
        activeProfile?.defaultOptions.first { $0.id.lowercased().contains("model") || $0.name.lowercased().contains("model") }
    }

    var body: some View {
        NavigationStack {
            Form {
                Section("Hand off to") {
                    Picker("Agent", selection: $selectedProfile) {
                        ForEach(profiles) { profile in
                            Text(profile.name).tag(profile.id)
                        }
                    }
                    if let opt = modelOption, !opt.values.isEmpty {
                        Picker(opt.name, selection: $selectedModel) {
                            ForEach(opt.values, id: \.value) { val in
                                Text(val.name).tag(val.value)
                            }
                        }
                    }
                }
                .listRowBackground(palette.popover)

                Section {
                    Text("Earlier turns stay visible in the timeline and a compact handoff summary is passed to the new agent.")
                        .font(.footnote)
                        .foregroundStyle(palette.muted)
                }
                .listRowBackground(Color.clear)
            }
            .scrollContentBackground(.hidden)
            .background(palette.background.ignoresSafeArea())
            .navigationTitle("Hand Off Thread")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Hand off") { performHandoff() }
                        .disabled(busy || selectedProfile.isEmpty)
                }
            }
            .onAppear {
                if selectedProfile.isEmpty {
                    selectedProfile = profiles.first { $0.id != currentProfileID }?.id ?? profiles.first?.id ?? ""
                    syncModel()
                }
            }
            .onChange(of: selectedProfile) { _, _ in syncModel() }
        }
    }

    private func syncModel() {
        if let opt = modelOption {
            modelOptionID = opt.id
            selectedModel = opt.currentValue
        } else {
            modelOptionID = nil
            selectedModel = ""
        }
    }

    private func performHandoff() {
        busy = true
        Task {
            do {
                try await model.send(
                    .handoff(
                        profileID: selectedProfile,
                        modelOptionID: modelOptionID,
                        modelValue: selectedModel.isEmpty ? nil : selectedModel
                    ),
                    to: threadID
                )
                toasts.show("Handed off to \(activeProfile?.name ?? selectedProfile)")
                dismiss()
            } catch {
                toasts.failed("Handoff failed", error)
            }
            busy = false
        }
    }
}

/// Drawer listing active and completed subagents spawned by a thread.
struct SubagentsSheet: View {
    let subagents: [Subagent]
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var expanded: Set<String> = []

    var body: some View {
        NavigationStack {
            List {
                ForEach(subagents) { sub in
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 8) {
                            Image(systemName: "person.2.fill")
                                .font(.caption)
                                .foregroundStyle(stateColor(sub.state))
                            Text(sub.name.isEmpty ? sub.id : sub.name)
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(palette.foreground)
                            Spacer()
                            Chip(text: sub.state.capitalized, tone: stateTone(sub.state))
                        }

                        if let task = sub.task, !task.isEmpty {
                            Text(task)
                                .font(.footnote)
                                .foregroundStyle(palette.muted)
                                .lineLimit(3)
                        }

                        HStack(spacing: 10) {
                            if let model = sub.model, !model.isEmpty {
                                Label(model, systemImage: "cpu").font(.caption).foregroundStyle(palette.dim)
                            }
                            if let branch = sub.branch, !branch.isEmpty {
                                Label(branch, systemImage: "arrow.triangle.branch").font(.caption).foregroundStyle(palette.dim)
                            }
                        }

                        if let activity = sub.activity, !activity.isEmpty {
                            Text(activity)
                                .font(.caption.monospaced())
                                .foregroundStyle(palette.foreground)
                                .padding(8)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .background(palette.canvas, in: RoundedRectangle(cornerRadius: 8))
                        }

                        if !sub.steps.isEmpty {
                            let isOpen = expanded.contains(sub.id)
                            Button {
                                if isOpen { expanded.remove(sub.id) } else { expanded.insert(sub.id) }
                            } label: {
                                Label(
                                    isOpen ? "Hide \(sub.steps.count) steps" : "Show \(sub.steps.count) steps",
                                    systemImage: isOpen ? "chevron.down" : "chevron.right"
                                )
                                .font(.caption.weight(.medium))
                                .foregroundStyle(palette.accent)
                            }
                            .buttonStyle(.plain)

                            if isOpen {
                                VStack(alignment: .leading, spacing: 4) {
                                    ForEach(Array(sub.steps.enumerated()), id: \.offset) { _, step in
                                        Text("• \(step)")
                                            .font(.caption)
                                            .foregroundStyle(palette.muted)
                                    }
                                }
                                .padding(.leading, 4)
                            }
                        }
                    }
                    .padding(.vertical, 4)
                    .listRowBackground(palette.popover)
                }
            }
            .listStyle(.insetGrouped)
            .scrollContentBackground(.hidden)
            .background(palette.background.ignoresSafeArea())
            .navigationTitle("Subagents (\(subagents.count))")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
    }

    private func stateTone(_ state: String) -> PillTone {
        switch state {
        case "running": .working
        case "completed": .done
        case "failed": .failed
        default: .muted
        }
    }

    private func stateColor(_ state: String) -> Color {
        palette.tone(stateTone(state))
    }
}

/// Fast `@` file mention picker backed by `/api/files/search`.
struct FileMentionPickerSheet: View {
    let cwd: String
    let onSelect: (String) -> Void
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var query = ""
    @State private var matches: [String] = []
    @State private var loading = false

    var body: some View {
        NavigationStack {
            List {
                if loading && matches.isEmpty {
                    Placeholder(loading: true, message: "Searching files…")
                        .listRowBackground(Color.clear)
                } else if matches.isEmpty {
                    Placeholder(systemImage: "doc.text.magnifyingglass", message: "No files found.")
                        .listRowBackground(Color.clear)
                } else {
                    ForEach(matches, id: \.self) { path in
                        Button {
                            onSelect(path)
                            dismiss()
                        } label: {
                            VStack(alignment: .leading, spacing: 2) {
                                Text((path as NSString).lastPathComponent)
                                    .font(.subheadline.weight(.medium))
                                    .foregroundStyle(palette.foreground)
                                Text(path)
                                    .font(.caption.monospaced())
                                    .foregroundStyle(palette.dim)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            }
                        }
                        .listRowBackground(palette.background)
                    }
                }
            }
            .listStyle(.plain)
            .scrollContentBackground(.hidden)
            .background(palette.background.ignoresSafeArea())
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search files to mention…")
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .navigationTitle("Mention File")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
            }
            .task(id: query) {
                loading = true
                if !query.isEmpty { try? await Task.sleep(for: .milliseconds(150)) }
                guard !Task.isCancelled else { return }
                if let res = try? await model.withService({ try await $0.searchFiles(cwd: cwd, query: query) }) {
                    matches = res.matches
                }
                loading = false
            }
        }
    }
}
