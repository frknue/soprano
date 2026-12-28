import SopranoKit
import SwiftUI

/// Git status, branch switching, staging, committing, pushing, and interactive diff review with
/// inline review comments sent directly back to the active agent thread.
struct GitReviewSheet: View {
    let cwd: String
    let threadID: String?
    @Environment(AppModel.self) private var model
    @Environment(Toasts.self) private var toasts
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var status: GitStatus?
    @State private var error: String?
    @State private var loading = true
    @State private var busy = false
    @State private var showsBranches = false
    @State private var showsCommit = false
    @State private var commitMessage = ""
    @State private var stageAllOnCommit = true

    var body: some View {
        NavigationStack {
            Group {
                if loading && status == nil {
                    Placeholder(loading: true, message: "Loading git status…")
                } else if let error, status == nil {
                    Placeholder(systemImage: "exclamationmark.triangle", message: error) {
                        Button("Try again") { Task { await load() } }.buttonStyle(QuietButtonStyle())
                    }
                } else if let status {
                    content(status)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(palette.background.ignoresSafeArea())
            .navigationTitle("Source Control")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        Task { await load() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .disabled(loading || busy)
                }
            }
            .task { await load() }
            .sheet(isPresented: $showsBranches) {
                if let status {
                    GitBranchesSheet(cwd: cwd, status: status) {
                        Task { await load() }
                    }
                    .environment(\.palette, palette)
                }
            }
            .sheet(isPresented: $showsCommit) {
                commitSheet
                    .environment(\.palette, palette)
                    .presentationDetents([.medium])
            }
        }
    }

    private func content(_ status: GitStatus) -> some View {
        let staged = status.changes.filter { $0.area == "staged" }
        let unstaged = status.changes.filter { $0.area == "unstaged" }
        let untracked = status.changes.filter { $0.area == "untracked" }
        return List {
            Section {
                HStack(spacing: 10) {
                    Button {
                        showsBranches = true
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "arrow.triangle.branch").foregroundStyle(palette.accent)
                            Text(status.branch).font(.headline).foregroundStyle(palette.foreground).lineLimit(1)
                            Image(systemName: "chevron.up.chevron.down").font(.caption2).foregroundStyle(palette.dim)
                        }
                    }
                    .buttonStyle(.plain)
                    Spacer()
                    if status.ahead > 0 {
                        Chip(text: "↑\(status.ahead)", tone: .done)
                    }
                    if status.behind > 0 {
                        Chip(text: "↓\(status.behind)", tone: .approval)
                    }
                }

                HStack(spacing: 10) {
                    Button {
                        stageAllOnCommit = staged.isEmpty
                        showsCommit = true
                    } label: {
                        Label("Commit", systemImage: "checkmark.circle")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(SolidButtonStyle())
                    .disabled(busy || status.changes.isEmpty)

                    Button {
                        push(setUpstream: status.ahead == 0)
                    } label: {
                        Label("Push", systemImage: "arrow.up.circle")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(QuietButtonStyle())
                    .disabled(busy)
                }
                .listRowInsets(EdgeInsets(top: 8, leading: 16, bottom: 8, trailing: 16))
            }
            .listRowBackground(palette.popover)

            if status.changes.isEmpty {
                Section {
                    Placeholder(systemImage: "checkmark.seal", message: "Working tree clean.")
                }
                .listRowBackground(Color.clear)
            } else {
                if !staged.isEmpty {
                    changeSection(title: "Staged", changes: staged, staged: true)
                }
                if !unstaged.isEmpty {
                    changeSection(title: "Changes", changes: unstaged, staged: false)
                }
                if !untracked.isEmpty {
                    changeSection(title: "Untracked", changes: untracked, staged: false)
                }
            }
        }
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .refreshable { await load() }
    }

    private func changeSection(title: String, changes: [GitChange], staged: Bool) -> some View {
        Section {
            ForEach(changes) { change in
                NavigationLink {
                    DiffReviewView(cwd: cwd, change: change, threadID: threadID)
                } label: {
                    HStack(spacing: 10) {
                        Text(change.status)
                            .font(.caption.weight(.bold).monospaced())
                            .foregroundStyle(statusColor(change.status))
                            .frame(width: 18)
                        VStack(alignment: .leading, spacing: 2) {
                            Text((change.path as NSString).lastPathComponent)
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(palette.foreground)
                                .lineLimit(1)
                            let dir = (change.path as NSString).deletingLastPathComponent
                            if !dir.isEmpty {
                                Text(dir)
                                    .font(.caption)
                                    .foregroundStyle(palette.dim)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            }
                        }
                        Spacer(minLength: 4)
                        if let added = change.added, let deleted = change.deleted {
                            HStack(spacing: 4) {
                                if added > 0 { Text("+\(added)").foregroundStyle(palette.diffAddForeground) }
                                if deleted > 0 { Text("−\(deleted)").foregroundStyle(palette.diffDeleteForeground) }
                            }
                            .font(.caption.monospacedDigit())
                        }
                    }
                }
                .swipeActions(edge: .trailing) {
                    if staged {
                        Button("Unstage", systemImage: "minus.circle") {
                            toggleStage(paths: [change.path], stage: false)
                        }
                        .tint(palette.approval)
                    } else {
                        Button("Stage", systemImage: "plus.circle") {
                            toggleStage(paths: [change.path], stage: true)
                        }
                        .tint(palette.done)
                    }
                }
            }
        } header: {
            HStack {
                Text("\(title) (\(changes.count))").textCase(nil)
                Spacer()
                Button(staged ? "Unstage all" : "Stage all") {
                    toggleStage(paths: changes.map(\.path), stage: !staged, all: !staged && title == "Changes" ? false : false)
                }
                .font(.caption.weight(.medium))
                .textCase(nil)
            }
        }
        .listRowBackground(palette.popover)
    }

    private var commitSheet: some View {
        NavigationStack {
            Form {
                Section("Commit message") {
                    TextField("Describe your changes…", text: $commitMessage, axis: .vertical)
                        .lineLimit(3...8)
                }
                .listRowBackground(palette.popover)

                Section {
                    Toggle("Stage all changes", isOn: $stageAllOnCommit)
                }
                .listRowBackground(palette.popover)
            }
            .scrollContentBackground(.hidden)
            .background(palette.background.ignoresSafeArea())
            .navigationTitle("Commit")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { showsCommit = false }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Commit") {
                        commit()
                    }
                    .disabled(busy || commitMessage.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
    }

    private func statusColor(_ letter: String) -> Color {
        switch letter {
        case "A", "?": palette.done
        case "D": palette.failed
        case "U": palette.approval
        default: palette.accent
        }
    }

    private func load() async {
        loading = true
        error = nil
        do {
            status = try await model.withService { try await $0.gitStatus(cwd: cwd) }
        } catch {
            self.error = error.localizedDescription
        }
        loading = false
    }

    private func toggleStage(paths: [String], stage: Bool, all: Bool = false) {
        busy = true
        Task {
            do {
                _ = try await model.withService { svc in
                    if stage {
                        try await svc.gitStage(cwd: cwd, paths: paths, all: all)
                    } else {
                        try await svc.gitUnstage(cwd: cwd, paths: paths, all: all)
                    }
                }
                await load()
            } catch {
                toasts.failed(stage ? "Could not stage" : "Could not unstage", error)
            }
            busy = false
        }
    }

    private func commit() {
        let message = commitMessage.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !message.isEmpty else { return }
        busy = true
        Task {
            do {
                let res = try await model.withService { try await $0.gitCommit(cwd: cwd, message: message, stageAll: stageAllOnCommit) }
                commitMessage = ""
                showsCommit = false
                toasts.show(res.message.isEmpty ? "Committed" : res.message)
                await load()
            } catch {
                toasts.failed("Commit failed", error)
            }
            busy = false
        }
    }

    private func push(setUpstream: Bool) {
        busy = true
        Task {
            do {
                let res = try await model.withService { try await $0.gitPush(cwd: cwd, setUpstream: setUpstream) }
                toasts.show(res.message.isEmpty ? "Pushed" : res.message)
                await load()
            } catch {
                toasts.failed("Push failed", error)
            }
            busy = false
        }
    }
}

/// Branch switcher + create branch modal.
struct GitBranchesSheet: View {
    let cwd: String
    let status: GitStatus
    let onChanged: () -> Void
    @Environment(AppModel.self) private var model
    @Environment(Toasts.self) private var toasts
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var newBranch = ""
    @State private var busy = false

    var body: some View {
        NavigationStack {
            List {
                Section("Create branch") {
                    HStack(spacing: 8) {
                        TextField("feat/my-branch", text: $newBranch)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        Button("Create") {
                            checkout(newBranch, create: true)
                        }
                        .buttonStyle(QuietButtonStyle(compact: true))
                        .disabled(busy || newBranch.trimmingCharacters(in: .whitespaces).isEmpty)
                    }
                }
                .listRowBackground(palette.popover)

                Section("Local branches") {
                    ForEach(status.branches, id: \.self) { branch in
                        Button {
                            checkout(branch, create: false)
                        } label: {
                            HStack {
                                Label(branch, systemImage: "arrow.triangle.branch")
                                    .foregroundStyle(palette.foreground)
                                Spacer()
                                if branch == status.branch {
                                    Image(systemName: "checkmark").foregroundStyle(palette.accent)
                                }
                            }
                        }
                        .disabled(busy || branch == status.branch)
                    }
                }
                .listRowBackground(palette.popover)
            }
            .scrollContentBackground(.hidden)
            .background(palette.background.ignoresSafeArea())
            .navigationTitle("Branches")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close") { dismiss() }
                }
            }
        }
    }

    private func checkout(_ branch: String, create: Bool) {
        let name = branch.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        busy = true
        Task {
            do {
                let res = try await model.withService { try await $0.gitCheckout(cwd: cwd, branch: name, create: create) }
                toasts.show(res.message)
                onChanged()
                dismiss()
            } catch {
                toasts.failed("Checkout failed", error)
            }
            busy = false
        }
    }
}

/// Interactive diff review view: tap any line to leave an inline review comment sent back to the agent!
struct DiffReviewView: View {
    let cwd: String
    let change: GitChange
    let threadID: String?
    @Environment(AppModel.self) private var model
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @State private var diffData: GitDiff?
    @State private var error: String?
    @State private var loading = true
    @State private var selectedLine: DiffLine?
    @State private var commentText = ""
    @State private var sendingComment = false

    var body: some View {
        Group {
            if loading {
                Placeholder(loading: true, message: "Loading diff…")
            } else if let error {
                Placeholder(systemImage: "exclamationmark.triangle", message: error)
            } else if let diffData {
                if diffData.isBinary {
                    Placeholder(systemImage: "doc.zipper", message: "Binary file changed.")
                } else if diffData.diff.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    Placeholder(systemImage: "doc.text", message: "No diff lines to display.")
                } else {
                    let parsed = Diff.parse(diffData.diff, fallbackPath: change.path)
                    let lang = SyntaxHighlight.language(forPath: change.path)
                    ScrollView {
                        VStack(alignment: .leading, spacing: 12) {
                            if threadID != nil {
                                Text("Tap any diff line below to send an inline review comment to this agent.")
                                    .font(.caption)
                                    .foregroundStyle(palette.muted)
                            }
                            ForEach(Array(parsed.enumerated()), id: \.offset) { _, file in
                                interactiveDiff(file.lines, language: lang)
                            }
                            if diffData.tooLarge {
                                Text("Diff truncated on mobile; full diff is available on the desktop.")
                                    .font(.caption)
                                    .foregroundStyle(palette.dim)
                            }
                        }
                        .padding(14)
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(palette.background.ignoresSafeArea())
        .navigationTitle((change.path as NSString).lastPathComponent)
        .navigationBarTitleDisplayMode(.inline)
        .task { await load() }
        .sheet(isPresented: Binding(
            get: { selectedLine != nil },
            set: { if !$0 { selectedLine = nil } }
        )) {
            reviewCommentSheet
                .environment(\.palette, palette)
                .presentationDetents([.medium])
        }
    }

    private func interactiveDiff(_ lines: [DiffLine], language: String) -> some View {
        let shown = Array(lines.prefix(DiffView.lineLimit))
        let ranges = Diff.changedRanges(shown)
        return ScrollView(.horizontal) {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(Array(shown.enumerated()), id: \.offset) { idx, line in
                    let isCode = line.kind != .hunk && line.kind != .meta
                    let num = line.kind == .delete ? line.oldNumber : line.newNumber
                    let sign = line.kind == .add ? "+" : line.kind == .delete ? "-" : " "
                    Button {
                        if isCode && threadID != nil {
                            selectedLine = line
                            commentText = ""
                        }
                    } label: {
                        HStack(spacing: 0) {
                            Text(isCode ? (num.map(String.init) ?? "") : "")
                                .foregroundStyle(palette.dim)
                                .frame(width: 38, alignment: .trailing)
                                .padding(.trailing, 6)
                            if isCode {
                                Text(sign)
                                    .foregroundStyle(line.kind == .add ? palette.diffAddForeground : line.kind == .delete ? palette.diffDeleteForeground : palette.dim)
                                    .frame(width: 12)
                            }
                            Text(highlightedLine(line, range: ranges[idx], language: language))
                                .foregroundStyle(isCode ? palette.foreground : palette.dim)
                                .padding(.trailing, 14)
                        }
                        .font(.mono)
                        .lineLimit(1)
                        .padding(.vertical, 2)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(lineBackground(line.kind))
                    }
                    .buttonStyle(.plain)
                }
            }
            .fixedSize(horizontal: true, vertical: false)
            .padding(.vertical, 4)
        }
        .background(palette.canvas, in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(palette.border))
    }

    private var reviewCommentSheet: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 12) {
                if let line = selectedLine {
                    let lineNum = line.newNumber ?? line.oldNumber ?? 0
                    Text("\(change.path):\(lineNum)")
                        .font(.caption.monospaced())
                        .foregroundStyle(palette.accent)
                    Text(line.text)
                        .font(.mono)
                        .padding(10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(palette.canvas, in: RoundedRectangle(cornerRadius: 8))
                }
                TextField("Write review comment for the agent…", text: $commentText, axis: .vertical)
                    .lineLimit(3...8)
                    .fieldStyle()
                Spacer()
            }
            .padding(16)
            .background(palette.background.ignoresSafeArea())
            .navigationTitle("Review Comment")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { selectedLine = nil }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Send") { sendReviewComment() }
                        .disabled(sendingComment || commentText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
    }

    private func sendReviewComment() {
        guard let threadID, let line = selectedLine else { return }
        let note = commentText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !note.isEmpty else { return }
        let lineNum = line.newNumber ?? line.oldNumber
        let loc = lineNum.map { "\(change.path):\($0)" } ?? change.path
        let prompt = "Review comment on `\(loc)`:\n```\n\(line.text)\n```\n\(note)"
        sendingComment = true
        Task {
            do {
                _ = try await model.sendReplyOrQueue(prompt, to: threadID)
                selectedLine = nil
                toasts.show("Review comment sent to agent")
            } catch {
                toasts.failed("Could not send review comment", error)
            }
            sendingComment = false
        }
    }

    private func highlightedLine(_ line: DiffLine, range: ChangedRange?, language: String) -> AttributedString {
        let isCode = line.kind != .hunk && line.kind != .meta
        let display = line.text.isEmpty ? " " : line.text
        var attr = isCode && !language.isEmpty ? palette.highlight(display, language: language) : AttributedString(display)
        if let range {
            let chars = Array(display)
            let middleEnd = max(range.prefix, chars.count - range.suffix)
            if range.prefix < middleEnd,
                let s = attr.index(attr.startIndex, offsetByCharacters: range.prefix) as AttributedString.Index?,
                let e = attr.index(attr.startIndex, offsetByCharacters: middleEnd) as AttributedString.Index?,
                s < e
            {
                attr[s..<e].backgroundColor = line.kind == .add ? palette.diffAddWord : palette.diffDeleteWord
            }
        }
        return attr
    }

    private func lineBackground(_ kind: DiffLine.Kind) -> Color {
        switch kind {
        case .add: palette.diffAdd
        case .delete: palette.diffDelete
        case .hunk, .meta: palette.hover
        case .context: .clear
        }
    }

    private func load() async {
        loading = true
        error = nil
        do {
            diffData = try await model.withService { try await $0.gitDiff(cwd: cwd, path: change.path, staged: change.isStaged) }
        } catch {
            self.error = error.localizedDescription
        }
        loading = false
    }
}
