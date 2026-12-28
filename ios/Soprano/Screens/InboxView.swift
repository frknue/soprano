import SopranoKit
import SwiftUI

enum InboxGrouping: String, CaseIterable, Identifiable {
    case status
    case project

    var id: String { rawValue }
    var title: String {
        switch self {
        case .status: "Status"
        case .project: "Project"
        }
    }
}

/// The agents in Soprano, grouped by status or project, with search, swipe actions, and host switcher.
struct InboxView: View {
    var isRegularWidth = false
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @State private var query = ""
    /// Collapsed sections, comma-separated; Stopped starts collapsed.
    @AppStorage("soprano.collapsedSections") private var collapsedSections = InboxSection.stopped.rawValue
    @AppStorage("soprano.inboxGrouping") private var groupingRaw = InboxGrouping.status.rawValue

    private var grouping: InboxGrouping {
        InboxGrouping(rawValue: groupingRaw) ?? .status
    }

    var body: some View {
        List {
            hostRow
            if let snapshot = model.snapshot {
                let needle = query.trimmingCharacters(in: .whitespaces).lowercased()
                let threads = needle.isEmpty ? snapshot.threads : snapshot.threads.filter { $0.matches(needle) }

                if grouping == .status {
                    ForEach(InboxSection.allCases) { section in
                        let members = threads.filter { (InboxSection(rawValue: $0.section) ?? .ready) == section }
                        if !members.isEmpty {
                            let isCollapsed = needle.isEmpty && collapsed.contains(section.rawValue)
                            Section {
                                if !isCollapsed {
                                    ForEach(members) { row($0) }
                                }
                            } header: {
                                sectionHeader(id: section.rawValue, title: section.title, count: members.count, collapsed: isCollapsed)
                            }
                        }
                    }
                } else {
                    let projectNames = Array(NSOrderedSet(array: threads.map { $0.project.isEmpty ? "Other" : $0.project })) as? [String] ?? []
                    ForEach(projectNames, id: \.self) { project in
                        let members = threads.filter { ($0.project.isEmpty ? "Other" : $0.project) == project }
                        let key = "project:\(project)"
                        let isCollapsed = needle.isEmpty && collapsed.contains(key)
                        Section {
                            if !isCollapsed {
                                ForEach(members) { row($0) }
                            }
                        } header: {
                            sectionHeader(id: key, title: project, count: members.count, collapsed: isCollapsed)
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
            ToolbarItemGroup(placement: .topBarTrailing) {
                Menu {
                    Picker("Group by", selection: $groupingRaw) {
                        ForEach(InboxGrouping.allCases) { mode in
                            Label(mode.title, systemImage: mode == .status ? "tray.full" : "folder")
                                .tag(mode.rawValue)
                        }
                    }
                    Divider()
                    Button {
                        router.showsCommandPalette = true
                    } label: {
                        Label("Quick Jump (⌘K)", systemImage: "command")
                    }
                } label: {
                    Image(systemName: grouping == .project ? "folder" : "line.3.horizontal.decrease.circle")
                }
                .accessibilityLabel("View options")

                Button {
                    router.openNewThread(isRegularWidth: isRegularWidth)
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

    private func toggle(_ key: String) {
        var sections = collapsed
        if sections.remove(key) == nil { sections.insert(key) }
        collapsedSections = sections.sorted().joined(separator: ",")
    }

    private var hostRow: some View {
        HStack(spacing: 8) {
            ConnectionDot(status: model.connection)
            if model.sessions.count > 1 {
                Menu {
                    ForEach(model.sessions) { host in
                        Button {
                            model.switchSession(host)
                        } label: {
                            HStack {
                                Text(host.displayName)
                                if host.id == model.session?.id { Image(systemName: "checkmark") }
                            }
                        }
                    }
                } label: {
                    HStack(spacing: 4) {
                        Text(model.snapshot?.hostName ?? model.session?.displayName ?? "")
                            .font(.subheadline)
                            .foregroundStyle(palette.muted)
                            .lineLimit(1)
                        Image(systemName: "chevron.up.chevron.down")
                            .font(.caption2)
                            .foregroundStyle(palette.dim)
                    }
                }
            } else {
                Text(model.snapshot?.hostName ?? model.session?.displayName ?? "")
                    .font(.subheadline)
                    .foregroundStyle(palette.muted)
                    .lineLimit(1)
            }
            Spacer()
            if !model.outbox.isEmpty {
                Button {
                    Task { await model.flushOutbox() }
                } label: {
                    Label("\(model.outbox.count) queued", systemImage: "arrow.up.circle")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(palette.approval)
                }
                .buttonStyle(.plain)
            }
        }
        .listRowBackground(Color.clear)
        .listRowSeparator(.hidden)
    }

    private func sectionHeader(id: String, title: String, count: Int, collapsed: Bool) -> some View {
        Button {
            toggle(id)
        } label: {
            HStack(spacing: 6) {
                Text(title).foregroundStyle(palette.foreground)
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
        .accessibilityLabel("\(title), \(count)")
        .accessibilityValue(collapsed ? "Collapsed" : "Expanded")
        .listRowInsets(EdgeInsets(top: 12, leading: 16, bottom: 6, trailing: 16))
        .background(palette.background)
    }

    @ViewBuilder
    private func row(_ thread: ThreadSummary) -> some View {
        let isSelected = isRegularWidth && router.selectedThreadID == thread.id
        Group {
            if isRegularWidth {
                Button {
                    router.openThread(thread.id, isRegularWidth: true)
                } label: {
                    rowContent(thread)
                }
                .buttonStyle(.plain)
            } else {
                NavigationLink(value: Route.thread(thread.id)) {
                    rowContent(thread)
                }
            }
        }
        .listRowBackground(isSelected ? palette.hover : palette.background)
        .listRowSeparatorTint(palette.border)
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            Button("Close", systemImage: "xmark.circle", role: .destructive) {
                act(.close, on: thread, "Could not close")
            }
            if thread.canStop {
                Button("Stop", systemImage: "stop.circle") {
                    act(.stop, on: thread, "Could not stop")
                }
                .tint(palette.approval)
            }
        }
        .swipeActions(edge: .leading, allowsFullSwipe: true) {
            if thread.canRestart {
                Button("Restart", systemImage: "arrow.clockwise") {
                    act(.restart, on: thread, "Could not restart")
                }
                .tint(palette.accent)
            }
        }
        .contextMenu {
            Button("Restart agent", systemImage: "arrow.clockwise") { act(.restart, on: thread, "Could not restart") }
                .disabled(!thread.canRestart)
            Button("Stop agent", systemImage: "stop.circle") { act(.stop, on: thread, "Could not stop") }
                .disabled(!thread.canStop)
            Divider()
            Button("Close thread", systemImage: "xmark.circle", role: .destructive) { act(.close, on: thread, "Could not close") }
        }
    }

    private func rowContent(_ thread: ThreadSummary) -> some View {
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
                if action == .close, router.selectedThreadID == thread.id {
                    router.selectedThreadID = nil
                }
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
                Button("Start a thread") { router.openNewThread(isRegularWidth: isRegularWidth) }
                    .buttonStyle(SolidButtonStyle())
            }
        }
    }
}
