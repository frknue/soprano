// Markdown in assistant messages: blocks parsed the way the PWA's markdown.js reads them, inline
// spans through Foundation's Markdown parser with links kept only for http(s) URLs.

import Foundation

public indirect enum MarkdownBlock: Sendable, Hashable {
    /// Inline Markdown; lines joined with newlines.
    case paragraph(String)
    case heading(level: Int, text: String)
    case code(language: String, text: String)
    case rule
    case quote([MarkdownBlock])
    case list(MarkdownList)
    case table(MarkdownTable)
}

public struct MarkdownList: Sendable, Hashable {
    public var ordered: Bool
    public var start: Int
    public var items: [Item]

    public struct Item: Sendable, Hashable {
        public var text: String
        /// A task item's state (`- [x] …`); nil for a plain item.
        public var checked: Bool?
        public var children: [MarkdownBlock]
    }
}

public struct MarkdownTable: Sendable, Hashable {
    public enum Alignment: Sendable, Hashable {
        case leading, center, trailing
    }

    public var header: [String]
    public var alignments: [Alignment?]
    /// Each row has as many cells as the header.
    public var rows: [[String]]
}

/// An immutable compiled pattern; NSRegularExpression is safe to share between threads.
private struct Pattern: @unchecked Sendable {
    let regex: NSRegularExpression

    init(_ pattern: String) {
        regex = try! NSRegularExpression(pattern: pattern)
    }

    func matches(_ text: String) -> Bool {
        regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil
    }

    /// The capture groups of the first match (empty string for a group that did not take part).
    func captures(_ text: String) -> [String]? {
        guard let match = regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) else { return nil }
        return (0..<match.numberOfRanges).map { index in
            Range(match.range(at: index), in: text).map { String(text[$0]) } ?? ""
        }
    }
}

public enum Markdown {
    private static let fence = Pattern(#"^(\s{0,3})(`{3,}|~{3,})\s*([^\s`]*)[^`]*$"#)
    private static let heading = Pattern(#"^\s{0,3}(#{1,6})\s+(.*?)(?:\s+#+)?\s*$"#)
    private static let rule = Pattern(#"^\s{0,3}([-*_])(?:\s*\1){2,}\s*$"#)
    private static let quote = Pattern(#"^\s{0,3}>"#)
    private static let quotePrefix = Pattern(#"^\s{0,3}>\s?"#)
    private static let listItem = Pattern(#"^(\s*)([-*+]|\d{1,9}[.)])\s+(.*)$"#)
    private static let blank = Pattern(#"^\s*$"#)
    private static let tableDivider = Pattern(#"^\s*\|?(\s*:?-+:?\s*\|)*\s*:?-+:?\s*\|?\s*$"#)
    private static let task = Pattern(#"^\[([ xX])\]\s+(.*)$"#)

    /// The blocks of `source`.
    public static func parse(_ source: String) -> [MarkdownBlock] {
        let normalized = source.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
        return blocks(normalized.split(separator: "\n", omittingEmptySubsequences: false).map(String.init))
    }

    private static func indent(_ line: String) -> Int {
        line.prefix { $0 == " " || $0 == "\t" }.reduce(0) { $0 + ($1 == "\t" ? 4 : 1) }
    }

    private static func isTableDivider(_ line: String) -> Bool {
        line.contains("-") && line.contains("|") && tableDivider.matches(line)
    }

    private static func startsBlock(_ lines: [String], _ index: Int) -> Bool {
        let line = lines[index]
        return fence.matches(line) || heading.matches(line) || rule.matches(line) || quote.matches(line)
            || listItem.matches(line)
            || (line.contains("|") && index + 1 < lines.count && isTableDivider(lines[index + 1]))
    }

    private static func blocks(_ lines: [String]) -> [MarkdownBlock] {
        var out: [MarkdownBlock] = []
        var i = 0
        while i < lines.count {
            let line = lines[i]
            if blank.matches(line) {
                i += 1
                continue
            }
            if let match = fence.captures(line) {
                let leading = match[1].count
                let marker = match[2]
                let close = Pattern(#"^\s{0,3}\#(marker.first == "`" ? "`" : "~"){\#(marker.count),}\s*$"#)
                var body: [String] = []
                i += 1
                while i < lines.count && !close.matches(lines[i]) {
                    body.append(String(lines[i].dropFirst(min(leading, indent(lines[i])))))
                    i += 1
                }
                i += 1
                out.append(.code(language: match[3], text: body.joined(separator: "\n")))
                continue
            }
            if let match = heading.captures(line) {
                out.append(.heading(level: match[1].count, text: match[2]))
                i += 1
                continue
            }
            if rule.matches(line) {
                out.append(.rule)
                i += 1
                continue
            }
            if quote.matches(line) {
                var body: [String] = []
                while i < lines.count
                    && (quote.matches(lines[i])
                        || (!blank.matches(lines[i]) && !startsBlock(lines, i) && !body.isEmpty))
                {
                    body.append(quotePrefix.regex.stringByReplacingMatches(
                        in: lines[i], range: NSRange(lines[i].startIndex..., in: lines[i]), withTemplate: ""))
                    i += 1
                }
                out.append(.quote(blocks(body)))
                continue
            }
            if line.contains("|") && i + 1 < lines.count && isTableDivider(lines[i + 1]) {
                let (parsed, next) = table(lines, i)
                out.append(.table(parsed))
                i = next
                continue
            }
            if listItem.matches(line) {
                let (parsed, next) = list(lines, i)
                out.append(.list(parsed))
                i = next
                continue
            }
            var paragraph = [line.trimmingCharacters(in: .whitespaces)]
            i += 1
            while i < lines.count && !blank.matches(lines[i]) && !startsBlock(lines, i) {
                paragraph.append(lines[i].trimmingCharacters(in: .whitespaces))
                i += 1
            }
            out.append(.paragraph(paragraph.joined(separator: "\n")))
        }
        return out
    }

    private static func splitRow(_ line: String) -> [String] {
        var text = Substring(line.trimmingCharacters(in: .whitespaces))
        if text.hasPrefix("|") { text = text.dropFirst() }
        if text.hasSuffix("|") && !text.hasSuffix("\\|") { text = text.dropLast() }
        let characters = Array(text)
        var cells: [String] = []
        var current = ""
        var k = 0
        while k < characters.count {
            if characters[k] == "\\" && k + 1 < characters.count && characters[k + 1] == "|" {
                current.append("|")
                k += 2
                continue
            }
            if characters[k] == "|" {
                cells.append(current.trimmingCharacters(in: .whitespaces))
                current = ""
            } else {
                current.append(characters[k])
            }
            k += 1
        }
        cells.append(current.trimmingCharacters(in: .whitespaces))
        return cells
    }

    private static func table(_ lines: [String], _ start: Int) -> (MarkdownTable, Int) {
        let header = splitRow(lines[start])
        let alignments: [MarkdownTable.Alignment?] = splitRow(lines[start + 1]).map { cell in
            let left = cell.hasPrefix(":")
            let right = cell.hasSuffix(":")
            return left && right ? .center : right ? .trailing : left ? .leading : nil
        }
        var i = start + 2
        var rows: [[String]] = []
        while i < lines.count && !blank.matches(lines[i]) && lines[i].contains("|") {
            let cells = splitRow(lines[i])
            rows.append(header.indices.map { $0 < cells.count ? cells[$0] : "" })
            i += 1
        }
        let aligned = header.indices.map { $0 < alignments.count ? alignments[$0] : nil }
        return (MarkdownTable(header: header, alignments: aligned, rows: rows), i)
    }

    private static func list(_ lines: [String], _ start: Int) -> (MarkdownList, Int) {
        let first = listItem.captures(lines[start])!
        let baseIndent = indent(lines[start])
        let ordered = first[2].first?.isNumber == true
        let startNumber = ordered ? Int(first[2].dropLast()) ?? 1 : 1
        var items: [(text: String, rest: [String])] = []
        var i = start
        while i < lines.count {
            let line = lines[i]
            let lineIndent = indent(line)
            if let match = listItem.captures(line), lineIndent == baseIndent {
                if (match[2].first?.isNumber == true) != ordered { break }
                items.append((match[3], []))
                i += 1
                continue
            }
            if blank.matches(line) {
                var j = i + 1
                while j < lines.count && blank.matches(lines[j]) { j += 1 }
                if j < lines.count
                    && (indent(lines[j]) > baseIndent || (listItem.matches(lines[j]) && indent(lines[j]) == baseIndent))
                {
                    if indent(lines[j]) > baseIndent { items[items.count - 1].rest.append("") }
                    i = j
                    continue
                }
                break
            }
            if lineIndent > baseIndent {
                items[items.count - 1].rest.append(line)
                i += 1
                continue
            }
            if !startsBlock(lines, i) {
                items[items.count - 1].text += " \(line.trimmingCharacters(in: .whitespaces))"
                i += 1
                continue
            }
            break
        }
        let parsed = items.map { item -> MarkdownList.Item in
            var text = item.text
            var checked: Bool?
            if let match = task.captures(text) {
                checked = match[1] != " "
                text = match[2]
            }
            var children: [MarkdownBlock] = []
            if !item.rest.isEmpty {
                let content = item.rest.filter { !blank.matches($0) }
                let dedent = content.map(indent).min() ?? 0
                children = blocks(item.rest.map { line in
                    let expanded = line.replacingOccurrences(of: "\t", with: "    ")
                    return String(expanded.dropFirst(min(dedent, indent(line))))
                })
            }
            return MarkdownList.Item(text: text, checked: checked, children: children)
        }
        return (MarkdownList(ordered: ordered, start: startNumber, items: parsed), i)
    }

    /// Inline Markdown (code spans, emphasis, strikethrough, links) as attributed text. Links stay
    /// only for http(s) URLs; bare URLs become links.
    public static func inline(_ text: String) -> AttributedString {
        var options = AttributedString.MarkdownParsingOptions(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        options.failurePolicy = .returnPartiallyParsedIfPossible
        var result = (try? AttributedString(markdown: text, options: options)) ?? AttributedString(text)
        for run in result.runs {
            if let url = run.link, !isWebURL(url) { result[run.range].link = nil }
        }
        linkBareURLs(in: &result)
        return result
    }

    private static func isWebURL(_ url: URL) -> Bool {
        ["http", "https"].contains(url.scheme?.lowercased() ?? "")
    }

    private static let bareURL = Pattern(#"(?<![\w/])https?://[^\s<>"`]+"#)

    private static func linkBareURLs(in text: inout AttributedString) {
        let plain = String(text.characters)
        guard plain.contains("http") else { return }
        let matches = bareURL.regex.matches(in: plain, range: NSRange(plain.startIndex..., in: plain))
        for match in matches.reversed() {
            guard var range = Range(match.range, in: plain) else { continue }
            // Trailing punctuation ends the sentence, not the URL (a closing parenthesis stays
            // when the URL opened one).
            while let last = plain[range].last, ".,;:!?)]'*_".contains(last),
                !(last == ")" && plain[range].contains("("))
            {
                range = range.lowerBound..<plain.index(before: range.upperBound)
            }
            guard let url = URL(string: String(plain[range])), isWebURL(url) else { continue }
            let lower = text.index(text.startIndex, offsetByCharacters: plain.distance(from: plain.startIndex, to: range.lowerBound))
            let upper = text.index(lower, offsetByCharacters: plain.distance(from: range.lowerBound, to: range.upperBound))
            let alreadyLinked = text[lower..<upper].runs.contains {
                $0.link != nil || $0.inlinePresentationIntent?.contains(.code) == true
            }
            if !alreadyLinked { text[lower..<upper].link = url }
        }
    }
}
