import SopranoKit
import SwiftUI

/// Diff lines with numbers, tinted from the theme's diff colors, the changed part of edited lines
/// marked. `plain` draws a write's whole content as numbered lines.
struct DiffView: View {
    let lines: [DiffLine]
    var plain = false
    @Environment(\.palette) private var palette
    @State private var width: CGFloat = 0

    /// A phone shows the start of a very long diff; all of it is on the desktop.
    static let lineLimit = 800

    var body: some View {
        let shown = Array(lines.prefix(Self.lineLimit))
        let ranges = plain ? [:] : Diff.changedRanges(shown)
        let numberWidth = CGFloat(max(2, String(shown.count + (shown.last?.newNumber ?? 0)).count)) * 8 + 8
        ScrollView(.horizontal) {
            VStack(alignment: .leading, spacing: 0) {
                // Every row spans the widest one, and at least the visible width.
                Color.clear.frame(width: max(width - 2, 0), height: 0)
                ForEach(Array(shown.enumerated()), id: \.offset) { index, line in
                    row(line, index: index, range: ranges[index], numberWidth: numberWidth)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                if lines.count > shown.count {
                    Text("… \(lines.count - shown.count) more lines are on the desktop")
                        .font(.caption)
                        .foregroundStyle(palette.dim)
                        .padding(8)
                }
            }
            .fixedSize(horizontal: true, vertical: false)
            .padding(.vertical, 4)
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
        .background(palette.canvas, in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(palette.border))
    }

    private func row(_ line: DiffLine, index: Int, range: ChangedRange?, numberWidth: CGFloat) -> some View {
        let kind = plain ? .context : line.kind
        let number: Int? = plain ? index + 1 : kind == .delete ? line.oldNumber : line.newNumber
        let sign = switch kind {
        case .add: "+"
        case .delete: "-"
        default: " "
        }
        let isHeader = kind == .hunk || kind == .meta
        return HStack(spacing: 0) {
            Text(isHeader ? "" : number.map(String.init) ?? "")
                .foregroundStyle(palette.dim)
                .frame(width: numberWidth, alignment: .trailing)
                .padding(.trailing, 6)
            if !isHeader {
                Text(sign).foregroundStyle(signColor(kind)).frame(width: 12)
            }
            Text(code(line.text, kind: kind, range: range))
                .foregroundStyle(isHeader ? palette.dim : palette.foreground)
                .padding(.trailing, 12)
        }
        .font(.mono)
        .lineLimit(1)
        .fixedSize(horizontal: true, vertical: false)
        .padding(.vertical, 1)
        .background(background(kind))
    }

    private func code(_ text: String, kind: DiffLine.Kind, range: ChangedRange?) -> AttributedString {
        guard let range else { return AttributedString(text.isEmpty ? " " : text) }
        let characters = Array(text)
        let middleEnd = max(range.prefix, characters.count - range.suffix)
        var before = AttributedString(String(characters[..<range.prefix]))
        var middle = AttributedString(String(characters[range.prefix..<middleEnd]))
        middle.backgroundColor = kind == .add ? palette.diffAddWord : palette.diffDeleteWord
        let after = AttributedString(String(characters[middleEnd...]))
        before.append(middle)
        before.append(after)
        return before
    }

    private func signColor(_ kind: DiffLine.Kind) -> Color {
        switch kind {
        case .add: palette.diffAddForeground
        case .delete: palette.diffDeleteForeground
        default: palette.dim
        }
    }

    private func background(_ kind: DiffLine.Kind) -> Color {
        switch kind {
        case .add: palette.diffAdd
        case .delete: palette.diffDelete
        case .hunk, .meta: palette.hover
        case .context: .clear
        }
    }
}
