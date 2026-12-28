import SopranoKit
import SwiftUI
import UIKit

/// Rows the person opened; kept while the conversation re-renders and scrolls.
@MainActor
@Observable
final class TimelineState {
    var expanded: Set<String> = []

    func toggle(_ key: String) {
        if expanded.remove(key) == nil { expanded.insert(key) }
    }
}

/// One turn: the message, its activity, and how it ended.
struct TurnView: View {
    let turn: Turn
    /// What the thread waits on from the person while this turn runs.
    let waiting: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if !turn.userText.isEmpty { UserBubble(text: turn.userText) }
            ForEach(turn.items) { item in
                TurnItemView(scope: turn.id, item: item)
            }
            TurnFooter(turn: turn, waiting: waiting)
        }
    }
}

struct TurnItemView: View {
    /// The turn (or `preamble`) the item belongs to: with the item, the key of its fold.
    let scope: String
    let item: TurnItem
    @Environment(\.palette) private var palette
    @Environment(ReadAloud.self) private var readAloud

    private var key: String { "\(scope):\(item.id)" }

    var body: some View {
        switch item.content {
        case .assistantMessage(let text, let isFinal):
            if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    MarkdownView(text, muted: !isFinal)
                    if isFinal {
                        HStack(spacing: 12) {
                            let speaking = readAloud.activeID == key
                            Button {
                                readAloud.speak(id: key, markdown: text)
                            } label: {
                                Label(
                                    speaking ? (readAloud.isPaused ? "Resume" : "Pause") : "Read aloud",
                                    systemImage: speaking ? (readAloud.isPaused ? "play.fill" : "pause.fill") : "speaker.wave.2"
                                )
                                .font(.caption)
                                .foregroundStyle(speaking ? palette.accent : palette.dim)
                            }
                            .buttonStyle(.plain)

                            Button {
                                UIPasteboard.general.string = text
                            } label: {
                                Label("Copy", systemImage: "doc.on.doc")
                                    .font(.caption)
                                    .foregroundStyle(palette.dim)
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
            }
        case .reasoning(let text):
            let title = WorkTitle(icon: "lightbulb", text: item.isActive ? "Thinking…" : "Thinking")
            if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                Fold(key: key) { title } content: { MarkdownView(text, muted: true) }
            } else if item.isActive {
                WorkRow { title }
            }
        case .command(let command, let output, let exitCode):
            CommandRow(key: key, item: item, command: command, output: output, exitCode: exitCode)
        case .fileChange(let files):
            VStack(alignment: .leading, spacing: 8) {
                ForEach(Array(files.enumerated()), id: \.offset) { index, change in
                    FileChangeRow(key: "\(key):\(index)", item: item, change: change)
                }
            }
        case .toolCall(let name, let category, let title, let input, let output):
            let summary = HStack(spacing: 8) {
                WorkTitle(icon: Self.toolIcons[category] ?? "wrench.and.screwdriver", text: title.isEmpty ? name : title)
                StatusChip(item: item)
            }
            if input == nil && output == nil {
                WorkRow { summary }
            } else {
                Fold(key: key) { summary } content: {
                    VStack(alignment: .leading, spacing: 6) {
                        if let input {
                            FoldLabel("Input")
                            OutputBlock(text: input)
                        }
                        if let output {
                            FoldLabel("Output")
                            OutputBlock(text: output)
                        }
                    }
                }
            }
        case .webSearch(let query):
            WorkRow {
                HStack(spacing: 8) {
                    WorkTitle(icon: "globe", verb: item.isActive ? "Searching" : "Searched", text: "“\(query)”")
                    StatusChip(item: item)
                }
            }
        case .approval(_, let detail, let decision):
            let accepted = decision == "accept" || decision == "accept_for_session"
            WorkRow {
                WorkTitle(icon: accepted ? "checkmark" : "xmark", verb: Self.decisions[decision] ?? decision, text: detail, code: true)
            }
        case .userInput(let dismissed, let answers):
            if dismissed {
                WorkRow { WorkTitle(icon: "questionmark.bubble", text: "Questions dismissed", muted: true) }
            } else {
                let title = answers.count == 1 ? "Answered: \(answers[0].question)" : "Answered \(answers.count) questions"
                Fold(key: key) { WorkTitle(icon: "questionmark.bubble", text: title) } content: {
                    VStack(alignment: .leading, spacing: 10) {
                        ForEach(Array(answers.enumerated()), id: \.offset) { _, answer in
                            VStack(alignment: .leading, spacing: 2) {
                                Text(answer.question).font(.footnote).foregroundStyle(palette.muted)
                                Text(answer.answer.isEmpty ? "No answer" : answer.answer).font(.subheadline)
                            }
                        }
                    }
                }
            }
        case .steer(let text):
            UserBubble(text: text, style: .steer)
        case .error(let message):
            ErrorBox(message: message)
        case .notice(let text):
            HStack(spacing: 10) {
                Rectangle().fill(palette.border).frame(height: 1)
                Text(text).font(.caption).foregroundStyle(palette.dim).layoutPriority(1)
                Rectangle().fill(palette.border).frame(height: 1)
            }
            .padding(.vertical, 4)
        case .unknown:
            EmptyView()
        }
    }

    static let toolIcons = [
        "read": "doc.text", "search": "magnifyingglass", "subagent": "person.2", "other": "wrench.and.screwdriver",
    ]
    static let decisions = [
        "accept": "Approved", "accept_for_session": "Allowed for this session", "decline": "Declined",
        "cancel": "Cancelled",
    ]
}

/// A row's icon and title; `verb` leads in the muted color, `code` draws the text monospaced.
struct WorkTitle: View {
    let icon: String
    var verb: String? = nil
    let text: String
    var code = false
    var muted = false
    @Environment(\.palette) private var palette

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: icon)
                .font(.footnote)
                .foregroundStyle(palette.dim)
                .frame(width: 16)
            (verb.map { Text("\($0) ").foregroundStyle(palette.muted) } ?? Text(""))
                + Text(text)
                .font(code ? .mono : .subheadline)
                .foregroundStyle(muted ? palette.muted : palette.foreground)
        }
        .font(.subheadline)
        .lineLimit(2)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// A row without a body; indented like a fold's title.
struct WorkRow<Summary: View>: View {
    @ViewBuilder let summary: Summary

    var body: some View {
        HStack(spacing: 8) {
            Color.clear.frame(width: 12, height: 1)
            summary
        }
    }
}

/// A row that opens to its details; open rows are kept in `TimelineState`.
struct Fold<Summary: View, Content: View>: View {
    let key: String
    @ViewBuilder let summary: Summary
    @ViewBuilder let content: () -> Content
    @Environment(TimelineState.self) private var state
    @Environment(\.palette) private var palette

    var body: some View {
        let open = state.expanded.contains(key)
        VStack(alignment: .leading, spacing: 8) {
            Button {
                state.toggle(key)
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: "chevron.right")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(palette.dim)
                        .rotationEffect(.degrees(open ? 90 : 0))
                        .frame(width: 12)
                    summary
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(open ? "Expanded" : "Collapsed")
            if open {
                content().padding(.leading, 20)
            }
        }
    }
}

struct FoldLabel: View {
    let text: String
    @Environment(\.palette) private var palette

    init(_ text: String) {
        self.text = text
    }

    var body: some View {
        Text(text).font(.caption.weight(.medium)).foregroundStyle(palette.muted)
    }
}

/// Running, failed, declined or stopped; nothing for a finished item.
struct StatusChip: View {
    let item: TurnItem

    var body: some View {
        if item.isActive {
            Spinner(size: 12)
        } else if item.status == "failed" {
            Chip(text: "Failed", tone: .failed)
        } else if item.status == "declined" {
            Chip(text: "Declined")
        } else if item.status == "interrupted" {
            Chip(text: "Stopped")
        }
    }
}

struct Chip: View {
    let text: String
    var tone: PillTone? = nil
    @Environment(\.palette) private var palette

    var body: some View {
        let color = tone.map(palette.tone) ?? palette.muted
        Text(text)
            .font(.caption2.weight(.medium))
            .foregroundStyle(color)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(tone == nil ? palette.raised : color.opacity(0.14), in: Capsule())
            .fixedSize()
    }
}

struct CommandRow: View {
    let key: String
    let item: TurnItem
    let command: String
    let output: String
    let exitCode: Int?
    @Environment(\.palette) private var palette

    var body: some View {
        let failed = (exitCode.map { $0 != 0 } ?? false) || item.status == "failed"
        Fold(key: key) {
            HStack(spacing: 8) {
                Image(systemName: "terminal").font(.footnote).foregroundStyle(palette.dim).frame(width: 16)
                Text(command)
                    .font(.mono)
                    .foregroundStyle(palette.foreground)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if item.isActive {
                    Spinner(size: 12)
                } else if let exitCode {
                    Chip(text: "exit \(exitCode)", tone: failed ? .failed : nil)
                } else {
                    StatusChip(item: item)
                }
            }
        } content: {
            VStack(alignment: .leading, spacing: 6) {
                OutputBlock(text: "$ \(command)")
                OutputBlock(text: output.isEmpty ? (item.isActive ? "" : "No output") : output, followsEnd: true)
            }
        }
    }
}

/// Monospaced output that scrolls sideways; a long one also scrolls down, starting at its end.
struct OutputBlock: View {
    let text: String
    var followsEnd = false
    @Environment(\.palette) private var palette

    var body: some View {
        let long = text.utf8.count > 1200 || text.filter { $0 == "\n" }.count > 16
        Group {
            if long {
                ScrollView([.horizontal, .vertical]) { content }
                    .defaultScrollAnchor(followsEnd ? .bottomLeading : .topLeading)
                    .frame(height: 300)
            } else {
                ScrollView(.horizontal) { content }
            }
        }
        .background(palette.canvas, in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(palette.border))
    }

    private var content: some View {
        Text(text)
            .font(.mono)
            .foregroundStyle(palette.foreground)
            .textSelection(.enabled)
            .fixedSize(horizontal: true, vertical: true)
            .padding(10)
    }
}

struct FileChangeRow: View {
    let key: String
    let item: TurnItem
    let change: FileChange
    @Environment(\.palette) private var palette

    private static let verbs = [
        "add": ("Creating", "Created"), "delete": ("Deleting", "Deleted"), "update": ("Editing", "Edited"),
        "move": ("Moving", "Moved"),
    ]

    var body: some View {
        if let diff = change.diff {
            Fold(key: key) { summary } content: {
                let lang = SyntaxHighlight.language(forPath: change.movePath ?? change.path)
                if change.isFullContent {
                    DiffView(lines: diff.split(separator: "\n", omittingEmptySubsequences: false).map {
                        DiffLine(kind: .context, text: String($0))
                    }, plain: true, language: lang)
                } else {
                    let files = Diff.parse(diff, fallbackPath: change.path)
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(Array(files.enumerated()), id: \.offset) { _, file in
                            if files.count > 1 { FoldLabel(file.path).font(.mono) }
                            DiffView(lines: file.lines, language: SyntaxHighlight.language(forPath: file.path))
                        }
                    }
                }
            }
        } else {
            WorkRow { summary }
        }
    }

    private var summary: some View {
        let verbs = change.isFullContent ? ("Writing", "Wrote") : Self.verbs[change.kind] ?? ("Editing", "Edited")
        let path = change.movePath.map { "\(change.path) → \($0)" } ?? change.path
        let slash = path.lastIndex(of: "/")
        let base = slash.map { String(path[path.index(after: $0)...]) } ?? path
        let directory = slash.map { String(path[...$0]) }
        return HStack(spacing: 8) {
            Image(systemName: "doc").font(.footnote).foregroundStyle(palette.dim).frame(width: 16)
            (Text("\(item.isActive ? verbs.0 : verbs.1) ").foregroundStyle(palette.muted)
                + Text(base).foregroundStyle(palette.foreground)
                + Text(directory.map { " \($0)" } ?? "").foregroundStyle(palette.dim))
                .font(.subheadline)
                .lineLimit(1)
                .truncationMode(.middle)
                .frame(maxWidth: .infinity, alignment: .leading)
            if let diff = change.diff {
                if change.isFullContent {
                    Text("\(diff.split(separator: "\n", omittingEmptySubsequences: false).count) lines")
                        .font(.caption).foregroundStyle(palette.dim)
                } else {
                    let stats = Diff.stats(diff)
                    HStack(spacing: 4) {
                        Text("+\(stats.additions)").foregroundStyle(palette.diffAddForeground)
                        Text("−\(stats.deletions)").foregroundStyle(palette.diffDeleteForeground)
                    }
                    .font(.caption.monospacedDigit())
                }
            }
        }
    }
}

struct ErrorBox: View {
    let message: String
    @Environment(\.palette) private var palette

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: "exclamationmark.triangle")
            Text(message).textSelection(.enabled)
        }
        .font(.subheadline)
        .foregroundStyle(palette.failed)
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(palette.failed.opacity(0.1), in: RoundedRectangle(cornerRadius: 10))
    }
}

struct UserBubble: View {
    enum Style {
        case sent, steer, queued, offline
    }

    let text: String
    var style: Style = .sent
    var subtitle: String? = nil
    var onEdit: (() -> Void)? = nil
    var onRemove: (() -> Void)? = nil
    var onRetry: (() -> Void)? = nil
    @Environment(\.palette) private var palette

    var body: some View {
        HStack {
            Spacer(minLength: 44)
            VStack(alignment: .trailing, spacing: 4) {
                switch style {
                case .sent: EmptyView()
                case .steer: Text("Steered").font(.caption).foregroundStyle(palette.dim)
                case .queued:
                    HStack(spacing: 10) {
                        Label("Queued", systemImage: "clock").font(.caption).foregroundStyle(palette.dim)
                        if let onEdit {
                            Button("Edit", action: onEdit).font(.caption.weight(.medium)).foregroundStyle(palette.accent)
                        }
                        if let onRemove {
                            Button("Remove", action: onRemove).font(.caption.weight(.medium)).foregroundStyle(palette.failed)
                        }
                    }
                case .offline:
                    HStack(spacing: 10) {
                        Label(subtitle ?? "Waiting for connection…", systemImage: "wifi.slash")
                            .font(.caption)
                            .foregroundStyle(palette.approval)
                        if let onRetry {
                            Button("Retry", action: onRetry).font(.caption.weight(.medium)).foregroundStyle(palette.accent)
                        }
                        if let onRemove {
                            Button("Delete", action: onRemove).font(.caption.weight(.medium)).foregroundStyle(palette.failed)
                        }
                    }
                }
                Text(text)
                    .foregroundStyle(palette.foreground)
                    .textSelection(.enabled)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background {
                        let shape = RoundedRectangle(cornerRadius: 16, style: .continuous)
                        switch style {
                        case .sent: shape.fill(palette.raised)
                        case .steer: shape.fill(palette.raised.opacity(0.6))
                        case .queued: shape.strokeBorder(palette.border, style: StrokeStyle(lineWidth: 1.5, dash: [5, 4]))
                        case .offline: shape.strokeBorder(palette.approval.opacity(0.6), style: StrokeStyle(lineWidth: 1.5, dash: [5, 4]))
                        }
                    }
            }
        }
        .contextMenu {
            Button("Copy", systemImage: "doc.on.doc") { UIPasteboard.general.string = text }
            if let onEdit {
                Button("Edit", systemImage: "pencil", action: onEdit)
            }
            if let onRetry {
                Button("Retry send", systemImage: "arrow.clockwise", action: onRetry)
            }
            if let onRemove {
                Button("Remove", systemImage: "trash", role: .destructive, action: onRemove)
            }
        }
    }
}

/// How a turn ended, or that it is still working.
struct TurnFooter: View {
    let turn: Turn
    let waiting: String?
    @Environment(\.palette) private var palette

    var body: some View {
        if turn.status == "running" {
            HStack(spacing: 8) {
                if let waiting, !turn.stopping {
                    Image(systemName: "clock")
                    Text(waiting)
                } else {
                    Spinner(size: 13, color: palette.working)
                    Text(turn.stopping ? "Stopping…" : "Working")
                    if !turn.stopping, let started = turn.startedAtMs {
                        LiveDuration(sinceMs: started).foregroundStyle(palette.dim).monospacedDigit()
                    }
                }
            }
            .font(.footnote)
            .foregroundStyle(palette.muted)
            .accessibilityElement(children: .combine)
        } else {
            let worked = turn.startedAtMs.flatMap { start in turn.completedAtMs.map { $0 - start } }
            if worked != nil || turn.status == "interrupted" || turn.failureMessage != nil {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 8) {
                        if let worked {
                            Text("Worked for \(Format.turnDuration(ms: worked))").font(.footnote).foregroundStyle(palette.dim)
                        }
                        if turn.status == "interrupted" { Chip(text: "Interrupted") }
                    }
                    if let failure = turn.failureMessage { ErrorBox(message: failure) }
                }
            }
        }
    }
}
