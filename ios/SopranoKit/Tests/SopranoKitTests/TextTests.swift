import Foundation
import Testing

@testable import SopranoKit

@Suite struct Formatting {
    @Test func durationsReadLikeTheDesktops() {
        #expect(Format.compactDuration(ms: 42_000) == "42s")
        #expect(Format.compactDuration(ms: 125_000) == "2m")
        #expect(Format.compactDuration(ms: 3_900_000) == "1h 5m")
        #expect(Format.turnDuration(ms: 450) == "450ms")
        #expect(Format.turnDuration(ms: 4_250) == "4.3s")
        #expect(Format.turnDuration(ms: 72_000) == "1m 12s")
        #expect(Format.turnDuration(ms: 3_600_000) == "1h")
        #expect(Format.relativeTime(ms: 1_000, now: 30_000) == "now")
        #expect(Format.relativeTime(ms: 1_000, now: 7_201_000) == "2h")
        #expect(Format.relativeTime(ms: 0, now: 7_201_000) == "")
    }

    @Test func pillsFollowTheAgentsStatus() {
        let running = ThreadSummary(id: "a", title: "", status: "running", sinceMs: 5)
        #expect(running.pill == Pill(tone: .working, label: "Working", sinceMs: 5))
        #expect(ThreadSummary(id: "a", title: "", status: "waiting", waitingReason: "approval").pill?.tone == .approval)
        #expect(ThreadSummary(id: "a", title: "", status: "waiting", waitingReason: "question").pill?.label == "Input")
        #expect(ThreadSummary(id: "a", title: "", status: "waiting", waitingReason: "turn").pill?.label == "Done")
        #expect(ThreadSummary(id: "a", title: "", status: "error").pill?.tone == .failed)
        #expect(ThreadSummary(id: "a", title: "", status: "idle").pill == nil)
        #expect(ThreadSummary(id: "a", title: "", status: "idle", needsAttention: true).pill?.label == "Done")
    }

    @Test func theFilterLooksAtTitleProjectAgentAndBranch() {
        let thread = ThreadSummary(id: "a", title: "Fix the build", project: "soprano", profileName: "Codex", branch: "fix/ci")
        #expect(thread.matches("build") && thread.matches("sopr") && thread.matches("codex") && thread.matches("fix/"))
        #expect(!thread.matches("shop"))
    }
}

@Suite struct Colors {
    @Test func hexAndRgbaColorsParse() throws {
        let hex = try #require(RGBA(css: "#7aa2f7"))
        #expect(abs(hex.red - 122.0 / 255) < 0.001 && hex.alpha == 1)
        #expect(RGBA(css: "#fff") == RGBA(red: 1, green: 1, blue: 1))
        let rgba = try #require(RGBA(css: "rgba(158, 206, 106, 0.14)"))
        #expect(abs(rgba.green - 206.0 / 255) < 0.001 && abs(rgba.alpha - 0.14) < 0.001)
        #expect(RGBA(css: "rgb(0 0 0 / 50%)")?.alpha == 0.5)
        #expect(abs((RGBA(css: "#ff000080")?.alpha ?? 0) - 128.0 / 255) < 0.001)
        #expect(RGBA(css: "") == nil && RGBA(css: "tomato") == nil && RGBA(css: "#12") == nil)
    }
}

@Suite struct Diffs {
    let diff = """
        diff --git a/src/lib.rs b/src/lib.rs
        index 1111111..2222222 100644
        --- a/src/lib.rs
        +++ b/src/lib.rs
        @@ -10,4 +10,4 @@ fn main() {
         let a = 1;
        -let total = compute(a, 2);
        +let total = compute(a, 3);
        --- a dashed line removed
         done();
        """

    @Test func aGitDiffSplitsIntoNumberedLines() throws {
        let files = Diff.parse(diff)
        #expect(files.count == 1)
        let file = try #require(files.first)
        #expect(file.path == "src/lib.rs" && file.status == .modified)
        #expect(file.additions == 1 && file.deletions == 2)
        #expect(file.lines.map(\.kind) == [.hunk, .context, .delete, .add, .delete, .context])
        #expect(file.lines[2].oldNumber == 11 && file.lines[3].newNumber == 11)
        #expect(file.lines[4].text == "-- a dashed line removed")
        #expect(file.lines[5].oldNumber == 13 && file.lines[5].newNumber == 12)
    }

    @Test func aBareHunkUsesTheFallbackPathAndCountsLikeTheStats() {
        let hunk = "@@ -1,2 +1,2 @@\n-old\n+new\n same"
        let files = Diff.parse(hunk, fallbackPath: "README.md")
        #expect(files.map(\.path) == ["README.md"])
        #expect(Diff.stats(hunk) == (1, 1))
    }

    @Test func anEditedLineMarksOnlyItsChangedMiddle() {
        let lines = Diff.parse(diff)[0].lines
        let ranges = Diff.changedRanges(lines)
        #expect(ranges[2] == ChangedRange(prefix: 23, suffix: 2))
        #expect(ranges[3] == ChangedRange(prefix: 23, suffix: 2))
        #expect(ranges[4] == nil)
    }
}

@Suite struct MarkdownBlocks {
    @Test func headingsParagraphsAndCodeBlocks() {
        let blocks = Markdown.parse("# Plan\n\nFirst line\nsecond line\n\n```swift\nlet x = 1\n```\n---")
        #expect(blocks == [
            .heading(level: 1, text: "Plan"),
            .paragraph("First line\nsecond line"),
            .code(language: "swift", text: "let x = 1"),
            .rule,
        ])
    }

    @Test func listsNestAndKnowTasksAndTheirStart() {
        let blocks = Markdown.parse("3. three\n4. four\n   - nested\n\n- [x] done\n- [ ] open")
        guard case .list(let ordered) = blocks.first, case .list(let tasks) = blocks.last else {
            Issue.record("expected two lists, got \(blocks)")
            return
        }
        #expect(ordered.ordered && ordered.start == 3)
        #expect(ordered.items.map(\.text) == ["three", "four"])
        guard case .list(let nested) = ordered.items[1].children.first else {
            Issue.record("expected a nested list")
            return
        }
        #expect(nested.items.map(\.text) == ["nested"])
        #expect(tasks.items.map(\.checked) == [true, false])
        #expect(tasks.items.map(\.text) == ["done", "open"])
    }

    @Test func tablesQuotesAndEscapedPipes() {
        let blocks = Markdown.parse("| a | b \\| c |\n|:--|--:|\n| 1 | 2 |\n| 3 |\n\n> quoted\nlazy")
        #expect(blocks == [
            .table(MarkdownTable(
                header: ["a", "b | c"], alignments: [.leading, .trailing], rows: [["1", "2"], ["3", ""]])),
            .quote([.paragraph("quoted\nlazy")]),
        ])
    }

    @Test func inlineMarkdownKeepsWebLinksOnlyAndLinksBareURLs() {
        let text = Markdown.inline("**Bold**, `code`, [docs](https://example.com), [bad](javascript:alert(1)) and https://soprano.dev/x.")
        #expect(String(text.characters) == "Bold, code, docs, bad and https://soprano.dev/x.")
        let links = text.runs.compactMap(\.link).map(\.absoluteString)
        #expect(links == ["https://example.com", "https://soprano.dev/x"])
        #expect(text.runs.contains { $0.inlinePresentationIntent?.contains(.code) == true })
        #expect(text.runs.contains { $0.inlinePresentationIntent?.contains(.stronglyEmphasized) == true })
    }
}

@Suite struct SyntaxHighlighting {
    @Test func languagesInferFromFilePathsAndTokenizeKeywordsStringsAndComments() {
        #expect(SyntaxHighlight.language(forPath: "src/main.rs") == "rust")
        #expect(SyntaxHighlight.language(forPath: "ios/App.swift") == "swift")
        #expect(SyntaxHighlight.language(forPath: "web/index.tsx") == "tsx")

        let tokens = SyntaxHighlight.tokenize("let name = \"Soprano\" // hi", language: "swift")
        #expect(tokens.contains(SyntaxToken("let", .keyword)))
        #expect(tokens.contains(SyntaxToken("\"Soprano\"", .string)))
        #expect(tokens.contains(SyntaxToken("// hi", .comment)))
    }
}
