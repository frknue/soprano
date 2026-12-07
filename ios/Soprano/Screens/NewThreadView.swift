import SopranoKit
import SwiftUI

/// Starts an agent: project, agent, first message.
struct NewThreadView: View {
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(\.palette) private var palette
    @AppStorage("soprano.lastProject") private var lastProject = ""
    @AppStorage("soprano.lastAgent") private var lastAgent = ""
    @State private var project = ""
    @State private var agent = ""
    @State private var message = ""
    @State private var error: String?
    @State private var starting = false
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
    }

    private var canStart: Bool {
        !starting && !project.isEmpty && !agent.isEmpty && !message.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private func form(_ snapshot: Snapshot) -> some View {
        Form {
            Section {
                Picker("Project", selection: $project) {
                    ForEach(snapshot.projects) { Text($0.name).tag($0.path) }
                }
                Picker("Agent", selection: $agent) {
                    ForEach(snapshot.agents) { Text($0.name).tag($0.id) }
                }
            } footer: {
                if let path = snapshot.projects.first(where: { $0.path == project })?.displayPath {
                    Text(path).font(.footnote.monospaced()).foregroundStyle(palette.dim)
                }
            }
            .listRowBackground(palette.popover)

            Section {
                TextField("What should the agent work on?", text: $message, axis: .vertical)
                    .lineLimit(5...12)
                    .focused($messageFocused)
            } header: {
                Text("Message").textCase(nil)
            } footer: {
                if let error {
                    Text(error).foregroundStyle(palette.failed)
                }
            }
            .listRowBackground(palette.popover)
        }
        .scrollContentBackground(.hidden)
        .safeAreaInset(edge: .bottom) {
            // Above the keyboard while the message is typed.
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
            }
            messageFocused = true
        }
    }

    private func start() {
        let prompt = message.trimmingCharacters(in: .whitespacesAndNewlines)
        guard canStart else { return }
        error = nil
        starting = true
        Task {
            do {
                let id = try await model.newThread(profileID: agent, cwd: project, prompt: prompt)
                lastProject = project
                lastAgent = agent
                router.path = id.map { [.thread($0)] } ?? []
            } catch {
                self.error = error.localizedDescription
            }
            starting = false
        }
    }
}
