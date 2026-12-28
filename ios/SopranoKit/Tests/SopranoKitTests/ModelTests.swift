import Foundation
import Testing

@testable import SopranoKit

/// Answers from a script instead of Soprano.
final class FakeService: SopranoService, @unchecked Sendable {
    private let lock = NSLock()
    private var threadAnswers: [Result<ThreadResponse, APIError>]
    private var snapshotAnswer: Result<Snapshot, APIError>
    private(set) var threadRequests: [(rev: String?, turns: Int?)] = []
    private(set) var sent: [(ThreadAction, String)] = []

    private var sendError: APIError?

    init(
        snapshot: Result<Snapshot, APIError> = .success(Snapshot(hostName: "Mac")),
        threads: [Result<ThreadResponse, APIError>] = [],
        sendError: APIError? = nil
    ) {
        snapshotAnswer = snapshot
        threadAnswers = threads
        self.sendError = sendError
    }

    func setSendError(_ error: APIError?) {
        lock.withLock { sendError = error }
    }

    func snapshot() async throws -> Snapshot {
        try lock.withLock { snapshotAnswer }.get()
    }

    func thread(_ id: String, rev: String?, turns: Int?) async throws -> ThreadResponse {
        let answer = lock.withLock {
            threadRequests.append((rev, turns))
            return threadAnswers.isEmpty ? .success(.unchanged) : threadAnswers.removeFirst()
        }
        return try answer.get()
    }

    func send(_ action: ThreadAction, to threadID: String) async throws {
        if let error = lock.withLock({ sendError }) { throw error }
        lock.withLock { sent.append((action, threadID)) }
    }

    func newThread(profileID: String, cwd: String, prompt: String, options: [(String, String)]) async throws -> String? {
        "pane-9:tab-1"
    }

    func liveRequest() -> URLRequest { URLRequest(url: URL(string: "ws://127.0.0.1:1/api/ws")!) }
}

@MainActor
@Suite struct Model {
    let session = PairedSession(server: URL(string: "https://mac.ts.net:8443")!, token: "secret")

    func defaults() -> UserDefaults {
        let name = "soprano-tests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: name)!
        defaults.removePersistentDomain(forName: name)
        return defaults
    }

    func model(_ service: FakeService, saved: PairedSession? = nil) -> (AppModel, MemorySessionStore) {
        let store = MemorySessionStore(saved ?? session)
        let model = AppModel(store: store, defaults: defaults(), connects: false, makeService: { _ in service })
        return (model, store)
    }

    @Test func aSavedPairingLoadsTheInboxAndRemembersTheComputersName() async throws {
        let snapshot = try JSONDecoder().decode(Snapshot.self, from: fixture("snapshot"))
        let (model, store) = model(FakeService(snapshot: .success(snapshot)))
        await model.reloadSnapshot()
        #expect(model.snapshot?.threads.count == 5)
        #expect(model.theme.background == "#1a1b26")
        #expect(store.load()?.hostName == "Soprano Dev")
    }

    @Test func aRevokedDeviceReturnsToPairingWithANotice() async {
        let (model, store) = model(FakeService(snapshot: .failure(.notPaired)))
        await model.reloadSnapshot()
        #expect(model.session == nil)
        #expect(store.load() == nil)
        #expect(model.pairNotice?.contains("no longer paired") == true)
    }

    @Test func anUnreachableComputerIsExplainedUntilTheInboxArrives() async throws {
        let (model, _) = model(FakeService(snapshot: .failure(.unreachable)))
        await model.reloadSnapshot()
        #expect(model.session != nil && model.loadError == .unreachable)
        model.apply(.snapshot(Snapshot(hostName: "Mac")))
        #expect(model.loadError == nil && model.snapshot?.hostName == "Mac")
    }

    @Test func pairingReplacesTheSessionAndClearsTheNotice() async throws {
        let store = MemorySessionStore()
        let paired = PairedSession(server: URL(string: "https://other.ts.net")!, token: "new")
        let model = AppModel(
            store: store, defaults: defaults(), connects: false, makeService: { _ in FakeService() },
            pairer: { link, name in
                #expect(link.code == "abcdefghijklmnop" && name == "iPhone")
                return paired
            })
        model.pairNotice = "old notice"
        try await model.pair(try #require(PairLink("https://other.ts.net/pair#t=abcdefghijklmnop")), deviceName: "iPhone")
        #expect(model.session == paired && store.load() == paired && model.pairNotice == nil)
    }

    @Test func anOpenThreadSendsItsRevisionAndKeepsItWhileUnchanged() async throws {
        let (rev, detail) = try decodeThread("thread-working")
        let service = FakeService(threads: [.success(.thread(rev: rev, detail: detail)), .success(.unchanged)])
        let (model, _) = model(service)
        let feed = try #require(model.open("pane-1:tab-1"))
        await feed.refresh().value
        #expect(feed.detail == detail)
        await feed.refresh().value
        #expect(feed.detail == detail)
        #expect(service.threadRequests.map(\.rev) == [nil, rev])
        feed.showAll()
        await feed.refresh().value
        #expect(service.threadRequests.last?.turns == 0)
    }

    @Test func aThreadThatIsGoneClearsAndOtherFailuresKeepTheConversation() async throws {
        let (rev, detail) = try decodeThread("thread-approval")
        let service = FakeService(threads: [
            .success(.thread(rev: rev, detail: detail)), .failure(.unreachable), .failure(APIError("Gone", status: 404)),
        ])
        let (model, _) = model(service)
        let feed = try #require(model.open("pane-2:tab-1"))
        await feed.refresh().value
        await feed.refresh().value
        #expect(feed.detail == detail && feed.error == .unreachable)
        await feed.refresh().value
        #expect(feed.detail == nil && feed.error?.isNotFound == true)
    }

    @Test func onlyTheOpenThreadsAnnouncementsFetchIt() async throws {
        let service = FakeService()
        let (model, _) = model(service)
        let feed = try #require(model.open("pane-1:tab-1"))
        await feed.refresh().value
        let before = service.threadRequests.count
        model.apply(.threadUpdated(threadID: "pane-2:tab-1"))
        try await Task.sleep(for: .milliseconds(50))
        #expect(service.threadRequests.count == before)
        model.close("pane-1:tab-1")
        #expect(model.feed == nil && feed.isClosed)
    }

    @Test func draftsSurviveAndEmptyOnesAreForgotten() {
        let (model, _) = model(FakeService())
        model.setDraft("half a thought", for: "pane-1:tab-1")
        #expect(model.draft(for: "pane-1:tab-1") == "half a thought")
        model.setDraft("", for: "pane-1:tab-1")
        #expect(model.draft(for: "pane-1:tab-1") == "")
    }

    @Test func multipleHostsCanBePairedSwitchedAndRemovedIndividually() async throws {
        let hostA = PairedSession(server: URL(string: "https://mac-a.ts.net:8443")!, token: "a", hostName: "Mac A")
        let hostB = PairedSession(server: URL(string: "https://mac-b.ts.net:8443")!, token: "b", hostName: "Mac B")
        let store = MemorySessionStore(hostA)
        let model = AppModel(
            store: store, defaults: defaults(), connects: false, makeService: { _ in FakeService() },
            pairer: { _, _ in hostB })
        try await model.pair(try #require(PairLink("https://mac-b.ts.net:8443/pair#t=abcdefghijklmnop")), deviceName: "iPhone")
        #expect(model.sessions.count == 2)
        #expect(model.session == hostB)
        model.switchSession(hostA)
        #expect(model.session == hostA)
        model.removeSession(hostA)
        #expect(model.sessions == [hostB] && model.session == hostB)
    }

    @Test func offlineRepliesQueueInOutboxAndFlushWhenReachable() async throws {
        let service = FakeService(sendError: .unreachable)
        let (model, _) = model(service)
        let queued = try await model.sendReplyOrQueue("hello offline", to: "pane-1:tab-1")
        #expect(queued)
        #expect(model.pendingMessages(for: "pane-1:tab-1").map(\.text) == ["hello offline"])
        service.setSendError(nil)
        await model.flushOutbox()
        #expect(model.pendingMessages(for: "pane-1:tab-1").isEmpty)
        #expect(service.sent.count == 1)
    }
}
