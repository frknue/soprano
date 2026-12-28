import Foundation
import Testing

@testable import SopranoKit

/// The fixtures are answers of the mobile demo server
/// (`cargo run -p soprano-mobile --example pwa_demo`), so they follow protocol.rs.
func fixture(_ name: String) throws -> Data {
    let url = try #require(Bundle.module.url(forResource: name, withExtension: "json", subdirectory: "Fixtures"))
    return try Data(contentsOf: url)
}

func decodeThread(_ name: String) throws -> (rev: String, detail: ThreadDetail) {
    let response = try JSONDecoder().decode(ThreadResponse.self, from: fixture(name))
    guard case .thread(let rev, let detail) = response else {
        Issue.record("\(name) is not a thread")
        throw CancellationError()
    }
    return (rev, detail)
}

@Suite struct Wire {
    @Test func theInboxDecodesWithItsThemeThreadsProjectsAndAgents() throws {
        let snapshot = try JSONDecoder().decode(Snapshot.self, from: fixture("snapshot"))
        #expect(snapshot.hostName == "Soprano Dev")
        #expect(snapshot.theme?.background == "#1a1b26")
        #expect(snapshot.theme?.diffAddWord == "rgba(158, 206, 106, 0.3)")
        #expect(snapshot.threads.count == 5)
        let approval = try #require(snapshot.threads.first { $0.id == "pane-2:tab-1" })
        #expect(approval.section == "needs_you")
        #expect(approval.waitingReason == "approval")
        #expect(approval.branch == "feat/mobile-pwa")
        #expect(snapshot.projects.map(\.displayPath) == ["~/git/soprano", "~/git/shop-theme", "~/git/ab_tool"])
        #expect(snapshot.agents.map(\.name) == ["omp", "Claude Code", "Codex"])
    }

    @Test func aWorkingThreadDecodesEveryKindOfActivity() throws {
        let (rev, detail) = try decodeThread("thread-working")
        #expect(rev == "3de6dd2a804b4019")
        #expect(detail.activeTurn != nil)
        #expect(detail.queuedPrompts == ["Also add a changelog line when you are done"])
        #expect(detail.options.map(\.name) == ["Model", "Thinking"])
        let kinds = Set(detail.turns.flatMap(\.items).map(\.kind))
        #expect(kinds == ["reasoning", "assistant_message", "tool_call", "web_search", "file_change", "steer", "command"])
        let unknown = detail.turns.flatMap(\.items).filter { $0.content == .unknown }
        #expect(unknown.isEmpty)
        let files = detail.turns.flatMap(\.items).compactMap { item -> [FileChange]? in
            if case .fileChange(let files) = item.content { return files }
            return nil
        }
        #expect(files.first?.first?.diff?.isEmpty == false)
    }

    @Test func anApprovalAndQuestionsDecodeWithTheirOptions() throws {
        let approval = try #require(try decodeThread("thread-approval").detail.pendingApproval)
        #expect(approval.isCommand)
        #expect(approval.reason == "Tag and publish the release")
        #expect(approval.primaryOption?.id == "allow")
        #expect(approval.options.map(\.allows) == [true, true, false])

        let input = try #require(try decodeThread("thread-question").detail.pendingInput)
        #expect(input.questions.map(\.id) == ["strategy", "markets"])
        #expect(input.questions[0].allowsOther && !input.questions[0].allowsMultiple)
        #expect(input.questions[1].allowsMultiple && !input.questions[1].takesText)
        #expect(input.questions[0].options[0].description == "Cached by Shopify per product, no app change.")
    }

    @Test func aLimitedConversationCountsTheTurnsItLeftOut() throws {
        let detail = try decodeThread("thread-long").detail
        #expect(detail.earlierTurns == 31)
        #expect(detail.turns.count == 3)
        #expect(detail.activeTurn == nil)
    }

    @Test func anUnchangedAnswerSaysSo() throws {
        let response = try JSONDecoder().decode(ThreadResponse.self, from: Data(#"{"unchanged":true}"#.utf8))
        guard case .unchanged = response else {
            Issue.record("expected unchanged")
            return
        }
    }

    @Test func unknownActivityAndMissingFieldsDoNotFailTheConversation() throws {
        let json = #"""
        {"rev":"1","thread":{"summary":{"id":"p:t","title":"New","status":"running","since_ms":null},
         "turns":[{"id":"t1","items":[
            {"kind":"hologram","id":"x","status":"completed","beam":1},
            {"kind":"assistant_message","id":"a","status":"completed","text":"Hi"}
         ]}],
         "future_field":{"nested":true}}}
        """#
        let response = try JSONDecoder().decode(ThreadResponse.self, from: Data(json.utf8))
        guard case .thread(_, let detail) = response else {
            Issue.record("expected a thread")
            return
        }
        #expect(detail.summary.sinceMs == 0)
        #expect(detail.summary.section == "ready")
        #expect(detail.turns[0].items.map(\.content) == [.unknown, .assistantMessage(text: "Hi", isFinal: true)])
        #expect(detail.options.isEmpty && detail.queuedPrompts.isEmpty)
    }

    @Test func socketMessagesDecodeAndUnknownOnesAreIgnored() throws {
        let decode = { (json: String) in try JSONDecoder().decode(ServerEvent.self, from: Data(json.utf8)) }
        guard case .threadUpdated(let id) = try decode(#"{"type":"thread_updated","thread_id":"pane-1:tab-1"}"#) else {
            Issue.record("expected thread_updated")
            return
        }
        #expect(id == "pane-1:tab-1")
        guard case .ping = try decode(#"{"type":"ping"}"#), case .unknown = try decode(#"{"type":"confetti"}"#) else {
            Issue.record("expected ping and unknown")
            return
        }
        let snapshot = String(decoding: try fixture("snapshot"), as: UTF8.self)
        guard case .snapshot(let inbox) = try decode(#"{"type":"snapshot","snapshot":\#(snapshot)}"#) else {
            Issue.record("expected a snapshot")
            return
        }
        #expect(inbox.threads.count == 5)
        #expect(inbox.accounts.first?.providerID == "claude")
        #expect(inbox.accounts.first?.accounts.first?.windows.first?.usedPercent == 42)
        #expect(inbox.automations.first?.id == "nightly-audit")
    }

    @Test func gitFilesPreviewAndTerminalPayloadsDecode() throws {
        let gitJSON = #"{"repo_root":"/repo","branch":"main","ahead":2,"behind":0,"changes":[{"path":"a.swift","area":"unstaged","status":"M","added":3,"deleted":1}],"branches":["main","feat/x"],"worktrees":[]}"#
        let status = try JSONDecoder().decode(GitStatus.self, from: Data(gitJSON.utf8))
        #expect(status.branch == "main" && status.ahead == 2 && status.changes.first?.path == "a.swift")

        let portsJSON = #"{"ports":[{"port":5173,"process":"vite"}]}"#
        let ports = try JSONDecoder().decode(PreviewPortsResponse.self, from: Data(portsJSON.utf8))
        #expect(ports.ports.first?.port == 5173 && ports.ports.first?.process == "vite")

        let termOut = try JSONDecoder().decode(TerminalServerEvent.self, from: Data(#"{"type":"output","data":"ok\n"}"#.utf8))
        guard case .output(let data) = termOut else {
            Issue.record("expected terminal output")
            return
        }
        #expect(data == "ok\n")
    }

    @Test func theWatchMessageNamesTheThreadOrNull() throws {
        let encode = { (id: String?) in String(decoding: try JSONEncoder().encode(WatchMessage(threadID: id)), as: UTF8.self) }
        let watching = try JSONSerialization.jsonObject(with: Data(try encode("pane-1:tab-1").utf8)) as? [String: Any]
        #expect(watching?["type"] as? String == "watch")
        #expect(watching?["thread_id"] as? String == "pane-1:tab-1")
        #expect(try encode(nil).contains(#""thread_id":null"#))
    }

    @Test func theThemeRoundTripsForTheNextLaunch() throws {
        let theme = try #require(try JSONDecoder().decode(Snapshot.self, from: fixture("snapshot")).theme)
        let again = try JSONDecoder().decode(DesktopTheme.self, from: JSONEncoder().encode(theme))
        #expect(again == theme)
    }
}
