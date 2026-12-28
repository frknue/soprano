import SopranoKit
import SwiftUI
import UIKit

/// Parsed Markdown by source text: a streaming message re-renders often and mostly unchanged.
@MainActor
enum MarkdownCache {
    private static var blocks: [String: [MarkdownBlock]] = [:]
    private static var inline: [String: AttributedString] = [:]

    static func blocks(_ text: String) -> [MarkdownBlock] {
        if let cached = blocks[text] { return cached }
        if blocks.count > 300 { blocks.removeAll() }
        let parsed = Markdown.parse(text)
        blocks[text] = parsed
        return parsed
    }

    static func inline(_ text: String) -> AttributedString {
        if let cached = inline[text] { return cached }
        if inline.count > 1000 { inline.removeAll() }
        let parsed = Markdown.inline(text)
        inline[text] = parsed
        return parsed
    }
}

/// An assistant message. `muted`: commentary and reasoning, smaller and in the muted color.
struct MarkdownView: View {
    let blocks: [MarkdownBlock]
    let muted: Bool

    init(_ text: String, muted: Bool = false) {
        blocks = MarkdownCache.blocks(text)
        self.muted = muted
    }

    init(blocks: [MarkdownBlock], muted: Bool) {
        self.blocks = blocks
        self.muted = muted
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { _, block in
                MarkdownBlockView(block: block, muted: muted)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct MarkdownBlockView: View {
    let block: MarkdownBlock
    let muted: Bool
    @Environment(\.palette) private var palette

    var body: some View {
        switch block {
        case .paragraph(let text):
            InlineText(text, muted: muted)
        case .heading(let level, let text):
            InlineText(text, muted: muted, font: level == 1 ? .title3.bold() : level == 2 ? .headline : .subheadline.bold())
                .padding(.top, 4)
        case .code(let language, let text):
            CodeBlock(language: language, code: text)
        case .rule:
            Rectangle().fill(palette.border).frame(height: 1).padding(.vertical, 4)
        case .quote(let children):
            HStack(alignment: .top, spacing: 10) {
                RoundedRectangle(cornerRadius: 1.5).fill(palette.border).frame(width: 3)
                AnyView(MarkdownView(blocks: children, muted: true))
            }
            .fixedSize(horizontal: false, vertical: true)
        case .list(let list):
            VStack(alignment: .leading, spacing: 6) {
                ForEach(Array(list.items.enumerated()), id: \.offset) { index, item in
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        marker(list, index, item)
                        VStack(alignment: .leading, spacing: 6) {
                            InlineText(item.text, muted: muted)
                            if !item.children.isEmpty {
                                AnyView(MarkdownView(blocks: item.children, muted: muted))
                            }
                        }
                    }
                }
            }
        case .table(let table):
            MarkdownTableView(table: table, muted: muted)
        }
    }

    @ViewBuilder
    private func marker(_ list: MarkdownList, _ index: Int, _ item: MarkdownList.Item) -> some View {
        if let checked = item.checked {
            Image(systemName: checked ? "checkmark.square.fill" : "square")
                .foregroundStyle(checked ? palette.accent : palette.dim)
                .accessibilityLabel(checked ? "Done" : "Not done")
        } else if list.ordered {
            Text("\(list.start + index).").monospacedDigit().foregroundStyle(palette.muted)
        } else {
            Text("•").foregroundStyle(palette.muted)
        }
    }
}

/// Inline Markdown with code spans on the raised surface and links in the accent color.
struct InlineText: View {
    let source: AttributedString
    let muted: Bool
    let font: Font?
    @Environment(\.palette) private var palette

    init(_ text: String, muted: Bool = false, font: Font? = nil) {
        source = MarkdownCache.inline(text)
        self.muted = muted
        self.font = font
    }

    var body: some View {
        Text(styled)
            .font(font ?? (muted ? .subheadline : .body))
            .foregroundStyle(muted ? palette.muted : palette.foreground)
            .textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
    }

    private var styled: AttributedString {
        var text = source
        for run in text.runs {
            if run.inlinePresentationIntent?.contains(.code) == true {
                text[run.range].font = .system(muted ? .footnote : .callout, design: .monospaced)
                text[run.range].backgroundColor = palette.raised
            }
            if run.link != nil {
                text[run.range].foregroundColor = palette.accent
            }
        }
        return text
    }
}

struct CodeBlock: View {
    let language: String
    let code: String
    @Environment(\.palette) private var palette
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text(language.isEmpty ? "code" : language).font(.caption).foregroundStyle(palette.dim)
                Spacer()
                Button {
                    UIPasteboard.general.string = code
                    copied = true
                } label: {
                    Label(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "doc.on.doc")
                        .font(.caption)
                }
                .buttonStyle(.plain)
                .foregroundStyle(palette.muted)
                .sensoryFeedback(.success, trigger: copied) { _, now in now }
                .task(id: copied) {
                    guard copied else { return }
                    try? await Task.sleep(for: .seconds(1.5))
                    copied = false
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            Rectangle().fill(palette.border).frame(height: 1)
            ScrollView(.horizontal) {
                Text(palette.highlight(code, language: language))
                    .font(.mono)
                    .foregroundStyle(palette.foreground)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: true, vertical: true)
                    .padding(12)
            }
        }
        .background(palette.canvas, in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(palette.border))
    }
}

struct MarkdownTableView: View {
    let table: MarkdownTable
    let muted: Bool
    @Environment(\.palette) private var palette

    var body: some View {
        ScrollView(.horizontal) {
            Grid(alignment: .leading, horizontalSpacing: 0, verticalSpacing: 0) {
                GridRow {
                    ForEach(Array(table.header.enumerated()), id: \.offset) { column, text in
                        cell(text, column: column).bold().background(palette.raised)
                    }
                }
                ForEach(Array(table.rows.enumerated()), id: \.offset) { _, row in
                    Divider().overlay(palette.border)
                    GridRow {
                        ForEach(Array(row.enumerated()), id: \.offset) { column, text in
                            cell(text, column: column)
                        }
                    }
                }
            }
            .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(palette.border))
            .clipShape(RoundedRectangle(cornerRadius: 8))
        }
    }

    private func cell(_ text: String, column: Int) -> some View {
        let alignment: Alignment = switch table.alignments[column] {
        case .center: .center
        case .trailing: .trailing
        default: .leading
        }
        return InlineText(text, muted: muted, font: .subheadline)
            .frame(minWidth: 60, maxWidth: 280, alignment: alignment)
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .gridColumnAlignment(alignment.horizontal)
    }
}
