import SopranoKit
import SwiftUI

/// Starts an agent: project, agent, optional model/effort config, and first message (with dictation).
struct NewThreadView: View {
    var isSheet = false
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(Toasts.self) private var toasts
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @AppStorage("soprano.lastProject") private var lastProject = ""
    @AppStorage("soprano.lastAgent") private var lastAgent = ""
    @State private var project = ""
    @State private var agent = ""
    @State private var selectedOptions: [String: String] = [:]
    @State private var message = ""
    @State private var error: String?
    @State private var starting = false
    @State private var dictation = VoiceDictation()
    @State private var dictationPrefix = ""
    @State private var createWorktree = false
    @State private var worktreeName = ""
    @FocusState private var messageFocused: Bool

    var body: some View {
        Group {
            if let snapshot = model.snapshot {
                if snapshot.projects.isEmpty || snapshot.agents.isEmpty {
                    Placeholder(
                        systemImage: "folder.badge.questionmark",
                        message: snapshot.projects.isEmpty
                            ? "Soprano knows no project yet. Open one on the computer, or add a project folder in its Settings."
                            : "No agent is set up in Soprano.")
                } else {
                    form(snapshot)
                }
            } else {
                Placeholder(loading: true, message: "Connecting to Soprano…")
            }
        }
        .frame(maxHeight: .infinity, alignment: .top)
        .background(palette.background.ignoresSafeArea())
        .navigationTitle("New thread")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if isSheet {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
            }
        }
        .onDisappear { dictation.stop() }
        .onChange(of: dictation.error) { _, err in
            if let err { toasts.show(err, isError: true) }
        }
    }

    private var canStart: Bool {
        !starting && !project.isEmpty && !agent.isEmpty && !message.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private func form(_ snapshot: Snapshot) -> some View {
        let activeProfile = snapshot.agents.first { $0.id == agent }
        return Form {
            Section {
                Picker("Project", selection: $project) {
                    ForEach(snapshot.projects) { Text($0.name).tag($0.path) }
                }
                Picker("Agent", selection: $agent) {
                    ForEach(snapshot.agents) { Text($0.name).tag($0.id) }
                }
                if let options = activeProfile?.defaultOptions, !options.isEmpty {
                    ForEach(options) { option in
                        Picker(option.name, selection: Binding(
                            get: { selectedOptions[option.id] ?? option.currentValue },
                            set: { selectedOptions[option.id] = $0 }
                        )) {
                            ForEach(option.values, id: \.value) { Text($0.name).tag($0.value) }
                        }
                    }
                }
            } footer: {
                if let path = snapshot.projects.first(where: { $0.path == project })?.displayPath {
                    Text(path).font(.footnote.monospaced()).foregroundStyle(palette.dim)
                }
            }
            .listRowBackground(palette.popover)

            Section {
                Toggle("Create isolated git worktree", isOn: $createWorktree)
                if createWorktree {
                    TextField("Worktree / branch slug (optional)", text: $worktreeName)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                }
            } footer: {
                if createWorktree {
                    Text("Starts the agent in a new linked worktree branched from HEAD.")
                }
            }
            .listRowBackground(palette.popover)

            Section {
                TextField(dictation.isRecording ? "Listening…" : "What should the agent work on?", text: $message, axis: .vertical)
                    .lineLimit(5...12)
                    .focused($messageFocused)
            } header: {
                HStack {
                    Text("Message").textCase(nil)
                    Spacer()
                    Button {
                        toggleDictation()
                    } label: {
                        Label(dictation.isRecording ? "Stop" : "Dictate", systemImage: dictation.isRecording ? "waveform" : "mic")
                            .font(.caption.weight(.medium))
                            .foregroundStyle(dictation.isRecording ? palette.failed : palette.accent)
                    }
                    .buttonStyle(.plain)
                }
            } footer: {
                if let error {
                    Text(error).foregroundStyle(palette.failed)
                }
            }
            .listRowBackground(palette.popover)
        }
        .scrollContentBackground(.hidden)
        .safeAreaInset(edge: .bottom) {
            Button {
                start()
            } label: {
                HStack(spacing: 8) {
                    if starting { ProgressView().controlSize(.small) }
                    Text(starting ? "Starting…" : "Start thread")
                }
                .frame(maxWidth: .infinity)
            }
            .buttonStyle(SolidButtonStyle())
            .disabled(!canStart)
            .padding(.horizontal, 20)
            .padding(.vertical, 8)
            .background(palette.background)
        }
        .foregroundStyle(palette.foreground)
        .onAppear {
            if project.isEmpty {
                project = snapshot.projects.first { $0.path == lastProject }?.path ?? snapshot.projects[0].path
            }
            if agent.isEmpty {
                agent = snapshot.agents.first { $0.id == lastAgent }?.id ?? snapshot.agents[0].id
                seedOptions(from: snapshot)
            }
            messageFocused = true
        }
        .onChange(of: agent) { _, _ in
            seedOptions(from: snapshot)
        }
    }

    private func seedOptions(from snapshot: Snapshot) {
        selectedOptions.removeAll()
        if let profile = snapshot.agents.first(where: { $0.id == agent }) {
            for opt in profile.defaultOptions {
                selectedOptions[opt.id] = opt.currentValue
            }
        }
    }

    private func toggleDictation() {
        if !dictation.isRecording {
            dictationPrefix = message.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        dictation.toggle { spoken in
            message = dictationPrefix.isEmpty ? spoken : "\(dictationPrefix) \(spoken)"
        }
    }

    private func start() {
        dictation.stop()
        let prompt = message.trimmingCharacters(in: .whitespacesAndNewlines)
        guard canStart else { return }
        error = nil
        starting = true
        let optionPairs = selectedOptions.compactMap { key, value in
            value.isEmpty ? nil : (key, value)
        }
        Task {
            do {
                var targetCwd = project
                if createWorktree {
                    let wt = try await model.withService { try await $0.gitCreateWorktree(cwd: project, name: worktreeName) }
                    targetCwd = wt.path
                }
                let id = try await model.newThread(profileID: agent, cwd: targetCwd, prompt: prompt, options: optionPairs)
                lastProject = project
                lastAgent = agent
                if isSheet {
                    if let id { router.selectedThreadID = id }
                    dismiss()
                } else {
                    router.path = id.map { [.thread($0)] } ?? []
                    if let id { router.selectedThreadID = id }
                }
            } catch {
                self.error = error.localizedDescription
            }
            starting = false
        }
    }
}
