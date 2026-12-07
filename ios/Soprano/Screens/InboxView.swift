import SopranoKit
import SwiftUI

/// The agents in the desktop's sections (Needs you, Working, Ready, Stopped), with a filter.
struct InboxView: View {
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @State private var query = ""
    /// Collapsed sections, comma-separated; Stopped starts collapsed.
    @AppStorage("soprano.collapsedSections") private var collapsedSections = InboxSection.stopped.rawValue

    var body: some View {
        List {
            hostRow
            if let snapshot = model.snapshot {
                let needle = query.trimmingCharacters(in: .whitespaces).lowercased()
                let threads = needle.isEmpty ? snapshot.threads : snapshot.threads.filter { $0.matches(needle) }
                ForEach(InboxSection.allCases) { section in
                    let members = threads.filter { (InboxSection(rawValue: $0.section) ?? .ready) == section }
                    if !members.isEmpty {
                        // A filter shows its hits wherever they are.
                        let isCollapsed = needle.isEmpty && collapsed.contains(section.rawValue)
                        Section {
                            if !isCollapsed {
                                ForEach(members) { row($0) }
                            }
                        } header: {
                            sectionHeader(section, count: members.count, collapsed: isCollapsed)
                        }
                    }
                }
                if threads.isEmpty {
                    emptyState(filtered: !needle.isEmpty)
                        .listRowBackground(Color.clear)
                        .listRowSeparator(.hidden)
                }
            } else if let failure = model.loadError {
                Placeholder(systemImage: "wifi.exclamationmark", message: failure.message) {
                    Button("Try again") {
                        model.resume()
                        Task { await model.reloadSnapshot() }
                    }
                    .buttonStyle(QuietButtonStyle())
                }
                .listRowBackground(Color.clear)
                .listRowSeparator(.hidden)
            } else {
                Placeholder(loading: true, message: "Connecting to Soprano…")
                    .listRowBackground(Color.clear)
                    .listRowSeparator(.hidden)
            }
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .background(palette.background.ignoresSafeArea())
        .searchable(text: $query, prompt: "Filter agents, projects, branches")
        .textInputAutocapitalization(.never)
        .refreshable { await model.reloadSnapshot() }
        .navigationTitle("Agents")
        .toolbar {
            ToolbarItem(placement: .topBarLeading) {
                Button {
                    router.showsSettings = true
                } label: {
                    Image(systemName: "gearshape")
                }
                .accessibilityLabel("Settings")
            }
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    router.path.append(.newThread)
                } label: {
                    Image(systemName: "square.and.pencil")
                }
                .accessibilityLabel("New thread")
            }
        }
    }

    private var collapsed: Set<String> {
        Set(collapsedSections.split(separator: ",").map(String.init))
    }

    private func toggle(_ section: InboxSection) {
        var sections = collapsed
        if sections.remove(section.rawValue) == nil { sections.insert(section.rawValue) }
        collapsedSections = sections.sorted().joined(separator: ",")
    }

    private var hostRow: some View {
        HStack(spacing: 8) {
            ConnectionDot(status: model.connection)
            Text(model.snapshot?.hostName ?? model.session?.hostName ?? "")
                .font(.subheadline)
                .foregroundStyle(palette.muted)
                .lineLimit(1)
        }
        .listRowBackground(Color.clear)
        .listRowSeparator(.hidden)
        .accessibilityElement(children: .combine)
    }

    private func sectionHeader(_ section: InboxSection, count: Int, collapsed: Bool) -> some View {
        Button {
            toggle(section)
        } label: {
            HStack(spacing: 6) {
                Text(section.title).foregroundStyle(palette.foreground)
                Text("\(count)").foregroundStyle(palette.dim)
                Image(systemName: "chevron.down")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(palette.dim)
                    .rotationEffect(.degrees(collapsed ? -90 : 0))
                Spacer()
            }
            .font(.subheadline.weight(.semibold))
            .textCase(nil)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(section.title), \(count)")
        .accessibilityValue(collapsed ? "Collapsed" : "Expanded")
        .listRowInsets(EdgeInsets(top: 12, leading: 16, bottom: 6, trailing: 16))
        .background(palette.background)
    }

    private func row(_ thread: ThreadSummary) -> some View {
        NavigationLink(value: Route.thread(thread.id)) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(thread.title.isEmpty ? "New thread" : thread.title)
                        .font(.body.weight(.medium))
                        .foregroundStyle(palette.foreground)
                        .lineLimit(2)
                    Spacer(minLength: 4)
                    if let pill = thread.pill {
                        StatusPill(pill: pill)
                    } else {
                        RelativeTime(ms: thread.sinceMs).font(.caption).foregroundStyle(palette.dim)
                    }
                }
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 12) { meta(thread, branch: true) }
                    HStack(spacing: 12) { meta(thread, branch: false) }
                }
                .font(.caption)
                .foregroundStyle(palette.muted)
                .lineLimit(1)
            }
            .padding(.vertical, 4)
        }
        .listRowBackground(palette.background)
        .listRowSeparatorTint(palette.border)
        .contextMenu {
            Button("Restart agent", systemImage: "arrow.clockwise") { act(.restart, on: thread, "Could not restart") }
                .disabled(!thread.canRestart)
            Button("Stop agent", systemImage: "stop.circle", role: .destructive) { act(.stop, on: thread, "Could not stop") }
                .disabled(!thread.canStop)
        }
    }

    @ViewBuilder
    private func meta(_ thread: ThreadSummary, branch: Bool) -> some View {
        metaItem("folder", thread.project)
        if branch, let name = thread.branch { metaItem("arrow.triangle.branch", name) }
        metaItem("cpu", thread.profileName)
    }

    private func metaItem(_ icon: String, _ text: String) -> some View {
        HStack(spacing: 4) {
            Image(systemName: icon).imageScale(.small).foregroundStyle(palette.dim)
            Text(text)
        }
    }

    private func act(_ action: ThreadAction, on thread: ThreadSummary, _ failure: String) {
        Task {
            do {
                try await model.send(action, to: thread.id)
            } catch {
                toasts.failed(failure, error)
            }
        }
    }

    @ViewBuilder
    private func emptyState(filtered: Bool) -> some View {
        if filtered {
            Placeholder(systemImage: "magnifyingglass", message: "No agent matches the filter.")
        } else {
            Placeholder(systemImage: "square.and.pencil", message: "No agents are open in Soprano.") {
                Button("Start a thread") { router.path.append(.newThread) }
                    .buttonStyle(SolidButtonStyle())
            }
        }
    }
}
