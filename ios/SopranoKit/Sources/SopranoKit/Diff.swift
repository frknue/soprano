// Unified diffs: split into files and lines with numbers, and the changed middle of edited lines
// (diff.js in the PWA).

import Foundation

public struct DiffLine: Sendable, Hashable {
    public enum Kind: Sendable, Hashable {
        case add, delete, context, hunk, meta
    }

    public var kind: Kind
    public var text: String
    public var oldNumber: Int?
    public var newNumber: Int?

    public init(kind: Kind, text: String, oldNumber: Int? = nil, newNumber: Int? = nil) {
        self.kind = kind
        self.text = text
        self.oldNumber = oldNumber
        self.newNumber = newNumber
    }
}

public struct DiffFile: Sendable, Hashable {
    public enum Status: Sendable, Hashable {
        case added, deleted, renamed, modified
    }

    public var path: String
    public var oldPath: String?
    public var newPath: String?
    public var status: Status
    public var binary: Bool
    public var additions: Int
    public var deletions: Int
    public var lines: [DiffLine]
}

/// Characters kept on both sides of an edited line; the rest between them is what changed.
public struct ChangedRange: Sendable, Hashable {
    public var prefix: Int
    public var suffix: Int
}

public enum Diff {
    /// Lines added and removed in a unified diff.
    public static func stats(_ diff: String) -> (additions: Int, deletions: Int) {
        var additions = 0
        var deletions = 0
        for line in diff.split(separator: "\n", omittingEmptySubsequences: false) {
            if line.hasPrefix("+++") || line.hasPrefix("---") { continue }
            if line.hasPrefix("+") {
                additions += 1
            } else if line.hasPrefix("-") {
                deletions += 1
            }
        }
        return (additions, deletions)
    }

    /// Splits a unified diff into its files.
    public static func parse(_ text: String, fallbackPath: String? = nil) -> [DiffFile] {
        struct Building {
            var oldPath: String?
            var newPath: String?
            var status: DiffFile.Status?
            var binary = false
            var additions = 0
            var deletions = 0
            var lines: [DiffLine] = []
            var inHunk = false
        }
        func stripPrefix(_ path: Substring) -> String? {
            let path = String(path.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false).first ?? "")
            if path == "/dev/null" { return nil }
            if path.hasPrefix("a/") || path.hasPrefix("b/") { return String(path.dropFirst(2)) }
            return path
        }

        var files: [Building] = []
        var oldNumber = 0
        var newNumber = 0
        let lines = text.replacingOccurrences(of: "\r\n", with: "\n")
            .split(separator: "\n", omittingEmptySubsequences: false)

        for (index, line) in lines.enumerated() {
            if line.hasPrefix("diff --git a/"), let range = line.range(of: " b/") {
                var file = Building()
                file.oldPath = String(line[line.index(line.startIndex, offsetBy: 13)..<range.lowerBound])
                file.newPath = String(line[range.upperBound...])
                files.append(file)
                continue
            }
            // A "--- " line is a file header only when "+++ " and a hunk follow; otherwise it is
            // a removed line that starts with "--".
            let isHeader = line.hasPrefix("--- ") && index + 2 < lines.count
                && lines[index + 1].hasPrefix("+++ ") && lines[index + 2].hasPrefix("@@ ")
            if isHeader, files.last.map({ $0.inHunk || !$0.lines.isEmpty }) ?? true {
                var file = Building()
                file.oldPath = stripPrefix(line.dropFirst(4))
                files.append(file)
                continue
            }
            if files.isEmpty {
                var file = Building()
                file.oldPath = fallbackPath
                file.newPath = fallbackPath
                files.append(file)
            }
            var file = files.removeLast()
            defer { files.append(file) }

            if !file.inHunk {
                if line.hasPrefix("--- ") {
                    file.oldPath = stripPrefix(line.dropFirst(4))
                    continue
                }
                if line.hasPrefix("+++ ") {
                    file.newPath = stripPrefix(line.dropFirst(4))
                    continue
                }
                if line.hasPrefix("new file mode") {
                    file.status = .added
                    continue
                }
                if line.hasPrefix("deleted file mode") {
                    file.status = .deleted
                    continue
                }
                if line.hasPrefix("rename from ") {
                    file.oldPath = String(line.dropFirst(12))
                    file.status = .renamed
                    continue
                }
                if line.hasPrefix("rename to ") {
                    file.newPath = String(line.dropFirst(10))
                    file.status = .renamed
                    continue
                }
                let skipped = [
                    "index ", "similarity index", "old mode", "new mode", "copy from", "copy to",
                    "dissimilarity index",
                ]
                if skipped.contains(where: { line.hasPrefix($0) }) { continue }
                if line.hasPrefix("Binary files ") && line.hasSuffix(" differ") {
                    file.binary = true
                    continue
                }
            }
            if let (old, new) = hunkStart(line) {
                file.inHunk = true
                oldNumber = old
                newNumber = new
                file.lines.append(DiffLine(kind: .hunk, text: String(line)))
                continue
            }
            if line.isEmpty && !file.inHunk { continue }
            switch line.first {
            case "+":
                file.lines.append(
                    DiffLine(kind: .add, text: String(line.dropFirst()), newNumber: file.inHunk ? newNumber : nil))
                if file.inHunk { newNumber += 1 }
                file.additions += 1
            case "-":
                file.lines.append(
                    DiffLine(kind: .delete, text: String(line.dropFirst()), oldNumber: file.inHunk ? oldNumber : nil))
                if file.inHunk { oldNumber += 1 }
                file.deletions += 1
            case " ":
                file.lines.append(
                    DiffLine(
                        kind: .context, text: String(line.dropFirst()), oldNumber: file.inHunk ? oldNumber : nil,
                        newNumber: file.inHunk ? newNumber : nil))
                if file.inHunk {
                    oldNumber += 1
                    newNumber += 1
                }
            case "\\":
                file.lines.append(DiffLine(kind: .meta, text: String(line)))
            default:
                // Not a diff line (a preview hunk's "PUT 12.=14:"): shown like a hunk header.
                if !line.isEmpty { file.lines.append(DiffLine(kind: .hunk, text: String(line))) }
            }
        }

        return files.compactMap { file in
            var lines = file.lines
            while let last = lines.last, last.kind == .context, last.text.isEmpty, last.oldNumber == nil {
                lines.removeLast()
            }
            guard !lines.isEmpty || file.binary || file.oldPath != nil || file.newPath != nil else { return nil }
            let status = file.status
                ?? (file.oldPath == nil && file.newPath != nil
                    ? .added : file.newPath == nil && file.oldPath != nil ? .deleted : .modified)
            return DiffFile(
                path: file.newPath ?? file.oldPath ?? fallbackPath ?? "file", oldPath: file.oldPath,
                newPath: file.newPath, status: status, binary: file.binary, additions: file.additions,
                deletions: file.deletions, lines: lines)
        }
    }

    /// `@@ -12,3 +14,5 @@`'s starting line numbers.
    private static func hunkStart(_ line: Substring) -> (Int, Int)? {
        guard line.hasPrefix("@@ -"), let end = line.dropFirst(3).range(of: " @@") else { return nil }
        let ranges = line[line.index(line.startIndex, offsetBy: 3)..<end.lowerBound].split(separator: " ")
        guard ranges.count == 2, ranges[0].hasPrefix("-"), ranges[1].hasPrefix("+"),
            let old = Int(ranges[0].dropFirst().split(separator: ",")[0]),
            let new = Int(ranges[1].dropFirst().split(separator: ",")[0])
        else { return nil }
        return (old, new)
    }

    /// Edited lines' changed middles: runs of removed lines followed by as many added ones are
    /// paired, and a pair that kept most of the line gets its changed part marked. Keyed by the
    /// line's index in `lines`.
    public static func changedRanges(_ lines: [DiffLine]) -> [Int: ChangedRange] {
        var ranges: [Int: ChangedRange] = [:]
        var index = 0
        while index < lines.count {
            guard lines[index].kind == .delete else {
                index += 1
                continue
            }
            var deletes: [Int] = []
            while index < lines.count && lines[index].kind == .delete {
                deletes.append(index)
                index += 1
            }
            var adds: [Int] = []
            while index < lines.count && lines[index].kind == .add {
                adds.append(index)
                index += 1
            }
            guard deletes.count == adds.count else { continue }
            for (delete, add) in zip(deletes, adds) {
                let before = Array(lines[delete].text)
                let after = Array(lines[add].text)
                var prefix = 0
                while prefix < before.count && prefix < after.count && before[prefix] == after[prefix] {
                    prefix += 1
                }
                var suffix = 0
                while suffix < before.count - prefix && suffix < after.count - prefix
                    && before[before.count - 1 - suffix] == after[after.count - 1 - suffix]
                {
                    suffix += 1
                }
                let changedBefore = before.count - prefix - suffix
                let changedAfter = after.count - prefix - suffix
                if prefix + suffix < 3 || (changedBefore == 0 && changedAfter == 0) { continue }
                if changedBefore > 0 { ranges[delete] = ChangedRange(prefix: prefix, suffix: suffix) }
                if changedAfter > 0 { ranges[add] = ChangedRange(prefix: prefix, suffix: suffix) }
            }
        }
        return ranges
    }
}
