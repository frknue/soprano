import Foundation
import Testing

@testable import SopranoKit

/// Against Soprano's real mobile server: start the demo
/// (`cargo run -p soprano-mobile --example pwa_demo`) and pass the pairing link it prints:
/// `SOPRANO_DEMO_PAIR_LINK='http://127.0.0.1:…/pair#t=…' swift test --filter DemoServer`.
/// Each link pairs once, so every run needs a fresh demo.
@MainActor
@Suite(.enabled(if: ProcessInfo.processInfo.environment["SOPRANO_DEMO_PAIR_LINK"] != nil), .serialized)
struct DemoServer {
    @Test func theAppPairsFollowsTheInboxLiveAndEveryActionReachesSoprano() async throws {
        let link = try #require(PairLink(ProcessInfo.processInfo.environment["SOPRANO_DEMO_PAIR_LINK"] ?? ""))
        let session = try await SopranoClient.pair(link, deviceName: "iPhone (Soprano app tests)")
        #expect(!session.token.isEmpty)

        // A used code is refused in Soprano's words.
        await #expect(throws: APIError.self) { try await SopranoClient.pair(link, deviceName: "again") }

        let client = SopranoClient(session: session)
        let snapshot = try await client.snapshot()
        #expect(snapshot.hostName == "Soprano Dev" && snapshot.threads.count == 5)

        // The WebSocket upgrade carries the session too: the inbox arrives over it.
        let live = try await firstLiveSnapshot(client)
        #expect(live.threads.count == 5)

        // Revisions: the same conversation is answered "unchanged".
        guard case .thread(let rev, let detail) = try await client.thread("pane-2:tab-1", rev: nil, turns: nil) else {
            Issue.record("expected the approval thread")
            return
        }
        guard case .unchanged = try await client.thread("pane-2:tab-1", rev: rev, turns: nil) else {
            Issue.record("expected unchanged")
            return
        }

        let approval = try #require(detail.pendingApproval)
        try await client.send(.approve(optionID: try #require(approval.primaryOption).id), to: "pane-2:tab-1")
        guard case .thread(_, let after) = try await client.thread("pane-2:tab-1", rev: rev, turns: 0) else {
            Issue.record("expected the approved thread")
            return
        }
        #expect(after.pendingApproval == nil)

        try await client.send(.reply("Looks good"), to: "pane-1:tab-1")
        try await everyOtherActionIsAccepted(client, snapshot: snapshot)

        let stranger = SopranoClient(session: PairedSession(server: session.server, token: "not-a-session"))
        await #expect { try await stranger.snapshot() } throws: { ($0 as? APIError)?.isUnauthorized == true }
    }

    /// Answers, options, Stop, Restart and New thread in the bodies Soprano's server parses.
    private func everyOtherActionIsAccepted(_ client: SopranoClient, snapshot: Snapshot) async throws {
        let question = "pane-3:tab-1"
        guard case .thread(_, let asked) = try await client.thread(question, rev: nil, turns: nil) else {
            Issue.record("expected the question thread")
            return
        }
        let input = try #require(asked.pendingInput)
        var answers: [String: [String]] = [:]
        for item in input.questions { answers[item.id] = [try #require(item.options.first).label] }
        try await client.send(.answer(answers), to: question)
        guard case .thread(_, let answered) = try await client.thread(question, rev: nil, turns: nil) else {
            Issue.record("expected the answered thread")
            return
        }
        #expect(answered.pendingInput == nil)
        try await client.send(.declineInput, to: question)

        // A chat's model picker: the choice comes back as the current value.
        let chat = try #require(
            await firstThread(client, snapshot) { !$0.options.isEmpty }, "no chat thread with options")
        let model = try #require(chat.options.first { $0.id == "model" })
        let other = try #require(model.values.first { $0.value != model.currentValue }).value
        try await client.send(.setOption(id: "model", value: other), to: chat.summary.id)
        guard case .thread(_, let changed) = try await client.thread(chat.summary.id, rev: nil, turns: nil) else {
            Issue.record("expected the chat thread")
            return
        }
        #expect(changed.options.first { $0.id == "model" }?.currentValue == other)

        for action in [ThreadAction.cancel, .stop, .restart] {
            try await client.send(action, to: "pane-1:tab-1")
        }

        // The demo cannot start agents and says so; that answer only comes once the body parsed.
        let project = try #require(snapshot.projects.first)
        let agent = try #require(snapshot.agents.first)
        await #expect {
            _ = try await client.newThread(profileID: agent.id, cwd: project.path, prompt: "Hello")
        } throws: {
            ($0 as? APIError)?.message == "The demo cannot start agents."
        }
    }

    private func firstThread(
        _ client: SopranoClient, _ snapshot: Snapshot, where matches: (ThreadDetail) -> Bool
    ) async -> ThreadDetail? {
        for summary in snapshot.threads {
            if case .thread(_, let detail)? = try? await client.thread(summary.id, rev: nil, turns: nil), matches(detail) {
                return detail
            }
        }
        return nil
    }

    private func firstLiveSnapshot(_ client: SopranoClient) async throws -> Snapshot {
        var received: Snapshot?
        let connection = LiveConnection(
            service: client,
            onEvent: { event in
                if case .snapshot(let snapshot) = event, received == nil { received = snapshot }
            },
            onStatus: { _ in },
            beforeReconnect: {})
        connection.start()
        defer { connection.stop() }
        for _ in 0..<100 where received == nil {
            try await Task.sleep(for: .milliseconds(100))
        }
        return try #require(received, "no snapshot over the live connection")
    }
}
