// The live connection to Soprano: a reconnecting WebSocket that carries the inbox, announces
// changed threads, and tells Soprano which thread this phone shows (socket.js in the PWA).

import Foundation

@MainActor
public final class LiveConnection {
    public enum Status: Sendable, Equatable {
        case connecting
        case open
        case closed
    }

    /// Soprano pings a quiet connection every 20 s; after this long without anything it is dead.
    static let idleTimeout: Duration = .seconds(45)
    static let minDelay = 1.0
    static let maxDelay = 15.0

    private let service: any SopranoService
    private let urlSession: URLSession
    private let onEvent: @MainActor (ServerEvent) -> Void
    private let onStatus: @MainActor (Status) -> Void
    /// Awaited before each attempt after a drop: a failed upgrade cannot tell a revoked device
    /// (401) from an unreachable computer, a plain request can.
    private let beforeReconnect: @MainActor () async -> Void

    private var task: URLSessionWebSocketTask?
    private var generation = 0
    private var running = false
    private var isOpen = false
    private var delay = minDelay
    private var watched: String?
    private var lastActivity = ContinuousClock.now
    private var retry: Task<Void, Never>?

    public init(
        service: any SopranoService,
        urlSession: URLSession = .soprano,
        onEvent: @escaping @MainActor (ServerEvent) -> Void,
        onStatus: @escaping @MainActor (Status) -> Void,
        beforeReconnect: @escaping @MainActor () async -> Void
    ) {
        self.service = service
        self.urlSession = urlSession
        self.onEvent = onEvent
        self.onStatus = onStatus
        self.beforeReconnect = beforeReconnect
    }

    public func start() {
        guard !running else { return }
        running = true
        connect()
    }

    public func stop() {
        running = false
        retry?.cancel()
        retry = nil
        drop()
        onStatus(.closed)
    }

    /// The thread on screen (nil: the inbox); Soprano announces its changes.
    public func watch(_ threadID: String?) {
        watched = threadID
        sendWatch()
    }

    /// Reconnects now when the connection is down or went quiet: the app came back to the
    /// foreground or the network changed.
    public func kick() {
        guard running else { return }
        if isOpen && ContinuousClock.now - lastActivity < Self.idleTimeout { return }
        retry?.cancel()
        retry = nil
        delay = Self.minDelay
        drop()
        connect()
    }

    private func connect() {
        generation += 1
        let current = generation
        isOpen = false
        onStatus(.connecting)
        let task = urlSession.webSocketTask(with: service.liveRequest())
        task.maximumMessageSize = 16 * 1024 * 1024
        self.task = task
        lastActivity = .now
        task.resume()

        Task { [weak self] in
            while true {
                let message: URLSessionWebSocketTask.Message
                do {
                    message = try await task.receive()
                } catch {
                    guard let self, self.generation == current else { return }
                    self.lost()
                    return
                }
                guard let self, self.generation == current else { return }
                self.received(message)
            }
        }
        // A connection that hangs, or goes quiet past Soprano's pings, counts as lost.
        Task { [weak self] in
            while true {
                try? await Task.sleep(for: .seconds(5))
                guard let self, self.generation == current else { return }
                if ContinuousClock.now - self.lastActivity > Self.idleTimeout {
                    self.lost()
                    return
                }
            }
        }
    }

    private func received(_ message: URLSessionWebSocketTask.Message) {
        lastActivity = .now
        if !isOpen {
            // Soprano sends the inbox first thing, so the first message means the upgrade worked.
            isOpen = true
            delay = Self.minDelay
            onStatus(.open)
            sendWatch()
        }
        let data: Data
        switch message {
        case .string(let text): data = Data(text.utf8)
        case .data(let bytes): data = bytes
        @unknown default: return
        }
        guard let event = try? JSONDecoder().decode(ServerEvent.self, from: data) else { return }
        onEvent(event)
    }

    private func sendWatch() {
        guard isOpen, let task, let data = try? JSONEncoder().encode(WatchMessage(threadID: watched)) else { return }
        task.send(.string(String(decoding: data, as: UTF8.self))) { _ in }
    }

    private func drop() {
        generation += 1
        isOpen = false
        task?.cancel(with: .goingAway, reason: nil)
        task = nil
    }

    private func lost() {
        guard running else { return }
        drop()
        onStatus(.closed)
        let wait = delay
        delay = min(delay * 1.7, Self.maxDelay)
        retry = Task { [weak self] in
            try? await Task.sleep(for: .seconds(wait))
            guard !Task.isCancelled, let self, self.running else { return }
            await self.beforeReconnect()
            guard !Task.isCancelled, self.running, self.task == nil else { return }
            self.connect()
        }
    }
}
