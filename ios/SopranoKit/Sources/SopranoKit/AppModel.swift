// App state: the pairing, the inbox the live connection keeps current, and the open thread
// (store.js and main.js in the PWA).

import Foundation
import Observation

/// The conversation of the thread on screen, fetched when Soprano announces a change.
@MainActor
@Observable
public final class ThreadFeed {
    public let id: String
    /// Nil until the first answer, and after the thread is gone.
    public private(set) var detail: ThreadDetail?
    /// The last request's failure; what is on screen stays.
    public private(set) var error: APIError?
    /// The whole conversation was asked for and is on its way.
    public private(set) var isLoadingAll = false

    /// A streaming agent changes several times a second; the conversation is fetched this often
    /// at most.
    static let minInterval: Duration = .milliseconds(500)

    @ObservationIgnored private let service: any SopranoService
    @ObservationIgnored private let onUnauthorized: @MainActor () -> Void
    @ObservationIgnored private var rev: String?
    /// Turns asked for: nil for Soprano's default, 0 for all.
    @ObservationIgnored private var turnLimit: Int?
    @ObservationIgnored private var inflight: Task<Void, Never>?
    @ObservationIgnored private var again = false
    @ObservationIgnored private var lastFetch: ContinuousClock.Instant?
    @ObservationIgnored private var loadingRetry: Task<Void, Never>?
    @ObservationIgnored public private(set) var isClosed = false

    init(id: String, service: any SopranoService, onUnauthorized: @escaping @MainActor () -> Void) {
        self.id = id
        self.service = service
        self.onUnauthorized = onUnauthorized
    }

    /// Fetches the conversation; overlapping calls coalesce into one follow-up fetch.
    @discardableResult
    public func refresh() -> Task<Void, Never> {
        if let inflight {
            again = true
            return inflight
        }
        let task = Task { [weak self] in
            guard let self else { return }
            await self.fetch()
            self.inflight = nil
            if self.again && !self.isClosed {
                self.again = false
                self.refresh()
            }
        }
        inflight = task
        return task
    }

    /// Loads the whole conversation instead of its newest turns.
    public func showAll() {
        turnLimit = 0
        isLoadingAll = true
        refresh()
    }

    func close() {
        isClosed = true
        loadingRetry?.cancel()
    }

    private func fetch() async {
        if let lastFetch {
            let wait = lastFetch + Self.minInterval - .now
            if wait > .zero { try? await Task.sleep(for: wait) }
        }
        guard !isClosed else { return }
        lastFetch = .now
        do {
            let response = try await service.thread(id, rev: rev, turns: turnLimit)
            guard !isClosed else { return }
            if error != nil { error = nil }
            if case .thread(let rev, let detail) = response {
                self.rev = rev
                self.detail = detail
            }
            if isLoadingAll { isLoadingAll = false }
            // A transcript still being read is announced when it arrives; ask again in case that
            // announcement was missed.
            loadingRetry?.cancel()
            if detail?.loading == true {
                loadingRetry = Task { [weak self] in
                    try? await Task.sleep(for: .milliseconds(1500))
                    guard !Task.isCancelled, let self, !self.isClosed else { return }
                    self.refresh()
                }
            }
        } catch {
            guard !isClosed else { return }
            let failure = error as? APIError ?? .unreachable
            if failure.isUnauthorized {
                onUnauthorized()
                return
            }
            // A thread that is gone has nothing left to show; any other failure keeps what is on
            // screen.
            if failure.isNotFound {
                detail = nil
                rev = nil
            }
            self.error = failure
            isLoadingAll = false
        }
    }
}

/// A reply queued locally on the phone while Soprano was unreachable.
public struct PendingMessage: Codable, Sendable, Hashable, Identifiable {
    public var id: UUID
    public var hostID: String
    public var threadID: String
    public var text: String
    public var createdAtMs: Int64
    public var lastError: String?

    public init(
        id: UUID = UUID(), hostID: String, threadID: String, text: String,
        createdAtMs: Int64 = Int64(Date().timeIntervalSince1970 * 1000), lastError: String? = nil
    ) {
        self.id = id
        self.hostID = hostID
        self.threadID = threadID
        self.text = text
        self.createdAtMs = createdAtMs
        self.lastError = lastError
    }
}

@MainActor
@Observable
public final class AppModel {
    /// All paired computers kept on this device.
    public private(set) var sessions: [PairedSession] = []
    /// Nil while this phone is not paired: the pair screen shows.
    public private(set) var session: PairedSession?
    /// The inbox; nil until Soprano first answered.
    public private(set) var snapshot: Snapshot?
    public private(set) var connection: LiveConnection.Status = .closed
    /// Why the pair screen shows again (the device was revoked on the computer).
    public var pairNotice: String?
    /// The thread on screen.
    public private(set) var feed: ThreadFeed?
    /// The desktop's colors: the inbox's, else the last ones seen, else the stand-ins.
    public private(set) var theme: DesktopTheme
    /// Why the inbox could not be loaded the last time it was asked for (Soprano unreachable);
    /// nil once it arrived.
    public private(set) var loadError: APIError?
    /// Messages waiting locally on this device to be sent when Soprano reconnects.
    public private(set) var outbox: [PendingMessage] = []

    public typealias Pairer = @Sendable (PairLink, String) async throws -> PairedSession

    @ObservationIgnored private let store: any SessionStore
    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored private let makeService: @MainActor (PairedSession) -> any SopranoService
    @ObservationIgnored private let pairer: Pairer
    @ObservationIgnored private let connects: Bool
    @ObservationIgnored private var service: (any SopranoService)?
    @ObservationIgnored private var live: LiveConnection?
    @ObservationIgnored private var drafts: [String: String]
    @ObservationIgnored private var flushingOutbox = false

    static let themeKey = "soprano.theme"
    static let draftsKey = "soprano.drafts"
    static let outboxKey = "soprano.outbox"

    /// `connects`: open the live connection (off in tests, which drive `apply` themselves).
    public init(
        store: any SessionStore,
        defaults: UserDefaults = .standard,
        connects: Bool = true,
        makeService: @escaping @MainActor (PairedSession) -> any SopranoService = { SopranoClient(session: $0) },
        pairer: @escaping Pairer = { link, name in try await SopranoClient.pair(link, deviceName: name) }
    ) {
        self.store = store
        self.defaults = defaults
        self.connects = connects
        self.makeService = makeService
        self.pairer = pairer
        theme = defaults.data(forKey: Self.themeKey)
            .flatMap { try? JSONDecoder().decode(DesktopTheme.self, from: $0) } ?? .standIn
        drafts = defaults.dictionary(forKey: Self.draftsKey) as? [String: String] ?? [:]
        outbox = defaults.data(forKey: Self.outboxKey)
            .flatMap { try? JSONDecoder().decode([PendingMessage].self, from: $0) } ?? []
        sessions = store.loadAll()
        if let saved = store.load() ?? sessions.first {
            if !sessions.contains(where: { $0.id == saved.id }) { sessions.insert(saved, at: 0) }
            begin(saved)
        }
    }

    // MARK: Pairing & Multi-Host

    /// Pairs with the Soprano a pairing link names; adds or replaces that computer and switches to it.
    public func pair(_ link: PairLink, deviceName: String) async throws {
        let newSession = try await pairer(link, deviceName)
        end()
        if let index = sessions.firstIndex(where: { $0.id == newSession.id }) {
            sessions[index] = newSession
        } else {
            sessions.append(newSession)
        }
        store.saveAll(sessions, activeID: newSession.id)
        pairNotice = nil
        begin(newSession)
    }

    /// Switches the active connection to another paired computer.
    public func switchSession(_ target: PairedSession) {
        guard target.id != session?.id, sessions.contains(where: { $0.id == target.id }) else { return }
        end()
        store.saveAll(sessions, activeID: target.id)
        pairNotice = nil
        begin(target)
    }

    /// Removes one paired computer; switches to another if one remains, else returns to pairing.
    public func removeSession(_ target: PairedSession, notice: String? = nil) {
        sessions.removeAll { $0.id == target.id }
        let wasActive = session?.id == target.id
        if wasActive {
            end()
            if let next = sessions.first {
                store.saveAll(sessions, activeID: next.id)
                begin(next)
            } else {
                session = nil
                store.saveAll([], activeID: nil)
                pairNotice = notice
            }
        } else {
            store.saveAll(sessions, activeID: session?.id)
        }
    }

    /// Forgets the current computer's pairing (or all pairings when no other remains).
    public func unpair(notice: String? = nil) {
        if let current = session {
            removeSession(current, notice: notice)
        } else {
            end()
            sessions = []
            session = nil
            store.saveAll([], activeID: nil)
            pairNotice = notice
        }
    }

    private func begin(_ session: PairedSession) {
        self.session = session
        let service = makeService(session)
        self.service = service
        if connects {
            let live = LiveConnection(
                service: service,
                onEvent: { [weak self] in self?.apply($0) },
                onStatus: { [weak self] in self?.connectionChanged($0) },
                beforeReconnect: { [weak self] in await self?.reloadSnapshot() })
            self.live = live
            live.start()
        }
        Task { await reloadSnapshot() }
    }

    private func end() {
        live?.stop()
        live = nil
        service = nil
        snapshot = nil
        loadError = nil
        connection = .closed
        feed?.close()
        feed = nil
    }

    private func unauthorized() {
        guard session != nil else { return }
        unpair(notice: "This device is no longer paired. Scan a new code in Settings ▸ Mobile.")
    }

    // MARK: Live state

    /// The app came back to the foreground or the network changed.
    public func resume() {
        live?.kick()
    }

    /// Asks for the inbox outside the live connection (pull to refresh, before reconnecting).
    public func reloadSnapshot() async {
        guard let service else { return }
        do {
            let snapshot = try await service.snapshot()
            if self.service != nil { setSnapshot(snapshot) }
        } catch {
            let failure = error as? APIError ?? .unreachable
            if failure.isUnauthorized {
                unauthorized()
            } else if self.service != nil, loadError != failure {
                loadError = failure
            }
        }
    }

    /// Applies one message from the live connection.
    public func apply(_ event: ServerEvent) {
        switch event {
        case .snapshot(let snapshot):
            setSnapshot(snapshot)
        case .threadUpdated(let threadID):
            if let feed, feed.id == threadID { feed.refresh() }
        case .ping, .unknown:
            break
        }
    }

    private func connectionChanged(_ status: LiveConnection.Status) {
        guard connection != status else { return }
        connection = status
        // Whatever changed while the connection was down is not announced again.
        if status == .open {
            feed?.refresh()
            Task { await flushOutbox() }
        }
    }

    private func setSnapshot(_ snapshot: Snapshot) {
        if loadError != nil { loadError = nil }
        if self.snapshot != snapshot { self.snapshot = snapshot }
        if let theme = snapshot.theme, !theme.background.isEmpty, theme != self.theme {
            self.theme = theme
            if let data = try? JSONEncoder().encode(theme) { defaults.set(data, forKey: Self.themeKey) }
        }
        if var session, !snapshot.hostName.isEmpty, session.hostName != snapshot.hostName {
            session.hostName = snapshot.hostName
            self.session = session
            if let index = sessions.firstIndex(where: { $0.id == session.id }) {
                sessions[index] = session
            }
            store.saveAll(sessions, activeID: session.id)
        }
    }

    /// The freshest summary of a thread: the inbox's, else the open conversation's.
    public func summary(for id: String) -> ThreadSummary? {
        snapshot?.threads.first { $0.id == id } ?? (feed?.id == id ? feed?.detail?.summary : nil)
    }

    // MARK: Threads

    /// Opens a thread's conversation and tells Soprano this phone shows it.
    @discardableResult
    public func open(_ threadID: String) -> ThreadFeed? {
        if let feed, feed.id == threadID { return feed }
        guard let service else { return nil }
        feed?.close()
        let feed = ThreadFeed(id: threadID, service: service, onUnauthorized: { [weak self] in self?.unauthorized() })
        self.feed = feed
        live?.watch(threadID)
        feed.refresh()
        return feed
    }

    public func close(_ threadID: String) {
        guard let feed, feed.id == threadID else { return }
        feed.close()
        self.feed = nil
        live?.watch(nil)
    }

    public func send(_ action: ThreadAction, to threadID: String) async throws {
        guard let service else { throw APIError.notPaired }
        do {
            try await service.send(action, to: threadID)
        } catch {
            if (error as? APIError)?.isUnauthorized == true { unauthorized() }
            throw error
        }
        if let feed, feed.id == threadID { feed.refresh() }
    }

    /// Starts an agent in a project; the new thread's id when Soprano names it.
    public func newThread(
        profileID: String, cwd: String, prompt: String, options: [(String, String)] = []
    ) async throws -> String? {
        guard let service else { throw APIError.notPaired }
        do {
            return try await service.newThread(profileID: profileID, cwd: cwd, prompt: prompt, options: options)
        } catch {
            if (error as? APIError)?.isUnauthorized == true { unauthorized() }
            throw error
        }
    }

    // MARK: Offline outbox

    /// Pending offline replies for `threadID` on the active computer.
    public func pendingMessages(for threadID: String) -> [PendingMessage] {
        guard let hostID = session?.id else { return [] }
        return outbox.filter { $0.hostID == hostID && $0.threadID == threadID }
    }

    /// Sends a reply, or saves it to the offline outbox when Soprano cannot be reached.
    /// Returns `true` when queued offline instead of delivered immediately.
    @discardableResult
    public func sendReplyOrQueue(_ text: String, to threadID: String) async throws -> Bool {
        guard let hostID = session?.id else { throw APIError.notPaired }
        do {
            try await send(.reply(text), to: threadID)
            return false
        } catch let error as APIError where error.status == 0 || error.status == 502 || error.status == 503 {
            outbox.append(PendingMessage(hostID: hostID, threadID: threadID, text: text))
            persistOutbox()
            return true
        }
    }

    public func removePendingMessage(_ id: UUID) {
        outbox.removeAll { $0.id == id }
        persistOutbox()
    }

    /// Attempts to deliver every pending message for the active computer in order.
    public func flushOutbox() async {
        guard !flushingOutbox, let hostID = session?.id, let service else { return }
        flushingOutbox = true
        defer { flushingOutbox = false }
        let items = outbox.filter { $0.hostID == hostID }
        for item in items {
            guard self.session?.id == hostID else { break }
            do {
                try await service.send(.reply(item.text), to: item.threadID)
                outbox.removeAll { $0.id == item.id }
                persistOutbox()
                if feed?.id == item.threadID { feed?.refresh() }
            } catch let error as APIError {
                if error.isUnauthorized {
                    unauthorized()
                    break
                }
                if let index = outbox.firstIndex(where: { $0.id == item.id }) {
                    outbox[index].lastError = error.message
                    persistOutbox()
                }
                if error.status == 0 { break }
            } catch {
                break
            }
        }
    }

    private func persistOutbox() {
        if outbox.isEmpty {
            defaults.removeObject(forKey: Self.outboxKey)
        } else if let data = try? JSONEncoder().encode(outbox) {
            defaults.set(data, forKey: Self.outboxKey)
        }
    }

    // MARK: Git & Files

    /// Executes an authenticated service call and handles 401 consistently.
    public func withService<T>(_ body: (any SopranoService) async throws -> T) async throws -> T {
        guard let service else { throw APIError.notPaired }
        do {
            return try await body(service)
        } catch {
            if (error as? APIError)?.isUnauthorized == true { unauthorized() }
            throw error
        }
    }

    /// Best working directory for a thread: its own `cwd`, else a matching project path.
    public func workingDirectory(for summary: ThreadSummary?) -> String? {
        if let cwd = summary?.cwd, !cwd.isEmpty { return cwd }
        if let name = summary?.project,
            let match = snapshot?.projects.first(where: { $0.name == name })
        {
            return match.path
        }
        return snapshot?.projects.first?.path
    }

    // MARK: Drafts

    /// The unsent message typed into a thread's composer.
    public func draft(for threadID: String) -> String {
        drafts[threadID] ?? ""
    }

    public func setDraft(_ text: String, for threadID: String) {
        if text.isEmpty {
            guard drafts.removeValue(forKey: threadID) != nil else { return }
        } else {
            guard drafts[threadID] != text else { return }
            drafts[threadID] = text
        }
        defaults.set(drafts, forKey: Self.draftsKey)
    }
}
