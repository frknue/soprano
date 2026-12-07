// HTTP client for Soprano's mobile API. Requests carry the paired session as the cookie the PWA
// gets, set explicitly: the app keeps the token in the Keychain, not in a cookie jar.

import Foundation

/// A request that failed, in words for the person.
public struct APIError: Error, Sendable, Equatable, LocalizedError {
    public var message: String
    /// The HTTP status; 0 when Soprano was not reached at all.
    public var status: Int

    public init(_ message: String, status: Int) {
        self.message = message
        self.status = status
    }

    public var errorDescription: String? { message }
    public var isUnauthorized: Bool { status == 401 }
    public var isNotFound: Bool { status == 404 }

    public static let unreachable = APIError(
        "Soprano is not reachable. Check that the computer is awake and Tailscale is connected.", status: 0)
    public static let notPaired = APIError("This device is not paired.", status: 401)

    /// The failure a response describes: the server's `{"error": …}`, a short plain-text answer
    /// from a proxy, or the status.
    public static func from(status: Int, body: Data) -> APIError {
        if status == 401 { return .notPaired }
        if let object = try? JSONSerialization.jsonObject(with: body) as? [String: Any],
            let message = object["error"] as? String, !message.isEmpty
        {
            return APIError(message, status: status)
        }
        let plain = String(decoding: body, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        if !plain.isEmpty && plain.count < 200 && !plain.hasPrefix("<") {
            return APIError(plain, status: status)
        }
        if status == 502 || status == 503 {
            return APIError(unreachable.message, status: status)
        }
        return APIError("The request failed (\(status)).", status: status)
    }
}

/// What the app asks of Soprano; `SopranoClient` over HTTP, fakes in tests.
public protocol SopranoService: Sendable {
    func snapshot() async throws -> Snapshot
    /// `rev`: the revision on screen, answered `.unchanged` while it stands. `turns`: the newest
    /// turns to load, 0 for all, nil for Soprano's default.
    func thread(_ id: String, rev: String?, turns: Int?) async throws -> ThreadResponse
    func send(_ action: ThreadAction, to threadID: String) async throws
    /// Starts an agent; the new thread's id when Soprano names it.
    func newThread(profileID: String, cwd: String, prompt: String) async throws -> String?
    /// The WebSocket upgrade request for the live connection.
    func liveRequest() -> URLRequest
}

/// Things the phone does to a thread.
public enum ThreadAction: Sendable, Equatable {
    case reply(String)
    case approve(optionID: String)
    case answer([String: [String]])
    case declineInput
    /// Stops the agent's tab.
    case stop
    case restart
    /// Interrupts a chat's running turn.
    case cancel
    case setOption(id: String, value: String)

    var path: String {
        switch self {
        case .reply: "reply"
        case .approve: "approve"
        case .answer: "input"
        case .declineInput: "decline-input"
        case .stop: "stop"
        case .restart: "restart"
        case .cancel: "cancel"
        case .setOption: "option"
        }
    }

    var body: [String: any Sendable] {
        switch self {
        case .reply(let text): ["text": text]
        case .approve(let optionID): ["option_id": optionID]
        case .answer(let answers): ["answers": answers]
        case .setOption(let id, let value): ["id": id, "value": value]
        case .declineInput, .stop, .restart, .cancel: [:]
        }
    }
}

extension URLSession {
    /// No cookie jar and no cache: the session token is sent explicitly, and every answer is live.
    public static let soprano: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpCookieAcceptPolicy = .never
        configuration.httpShouldSetCookies = false
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.timeoutIntervalForRequest = 20
        configuration.waitsForConnectivity = false
        return URLSession(configuration: configuration)
    }()
}

/// Characters a path segment keeps unescaped (RFC 3986 unreserved); a thread id's `:` is escaped
/// the way the PWA's `encodeURIComponent` does.
private let unreserved = CharacterSet(
    charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~")

public final class SopranoClient: SopranoService {
    public let session: PairedSession
    private let urlSession: URLSession

    public init(session: PairedSession, urlSession: URLSession = .soprano) {
        self.session = session
        self.urlSession = urlSession
    }

    /// Redeems a pairing link's code; Soprano answers with this phone's session.
    public static func pair(
        _ link: PairLink, deviceName: String, urlSession: URLSession = .soprano
    ) async throws -> PairedSession {
        var request = URLRequest(url: endpoint(link.server, "/api/pair"))
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        request.httpBody = try JSONSerialization.data(withJSONObject: ["token": link.code, "device_name": deviceName])
        let (data, response) = try await load(request, with: urlSession)
        guard (200..<300).contains(response.statusCode) else {
            // A wrong or used code is a 401 too; its message says which.
            throw APIError.from(status: response.statusCode == 401 ? 400 : response.statusCode, body: data)
        }
        guard let header = response.value(forHTTPHeaderField: "Set-Cookie"),
            let token = sessionToken(fromSetCookie: header)
        else {
            throw APIError("Soprano paired this phone but sent no session. Update Soprano on the computer.", status: 0)
        }
        return PairedSession(server: link.server, token: token)
    }

    public func snapshot() async throws -> Snapshot {
        try await decode(Snapshot.self, from: request("/api/snapshot"))
    }

    public func thread(_ id: String, rev: String?, turns: Int?) async throws -> ThreadResponse {
        var query: [URLQueryItem] = []
        if let rev { query.append(URLQueryItem(name: "rev", value: rev)) }
        if let turns { query.append(URLQueryItem(name: "turns", value: String(turns))) }
        return try await decode(ThreadResponse.self, from: request(Self.threadPath(id), query: query))
    }

    public func send(_ action: ThreadAction, to threadID: String) async throws {
        _ = try await perform(request("\(Self.threadPath(threadID))/\(action.path)", body: action.body))
    }

    public func newThread(profileID: String, cwd: String, prompt: String) async throws -> String? {
        let body: [String: any Sendable] = [
            "profile_id": profileID, "cwd": cwd, "prompt": prompt, "options": [[String]](),
        ]
        let data = try await perform(request("/api/threads", body: body))
        let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        return object?["thread_id"] as? String
    }

    public func liveRequest() -> URLRequest {
        var components = URLComponents(url: session.server, resolvingAgainstBaseURL: false)!
        components.scheme = components.scheme == "https" ? "wss" : "ws"
        components.percentEncodedPath = "/api/ws"
        var request = URLRequest(url: components.url!)
        authorize(&request)
        return request
    }

    /// `/api/threads/<id>` with the id escaped as one path segment.
    public static func threadPath(_ id: String) -> String {
        "/api/threads/\(id.addingPercentEncoding(withAllowedCharacters: unreserved) ?? id)"
    }

    static func endpoint(_ server: URL, _ path: String, query: [URLQueryItem] = []) -> URL {
        var components = URLComponents(url: server, resolvingAgainstBaseURL: false)!
        components.percentEncodedPath = path
        components.queryItems = query.isEmpty ? nil : query
        return components.url!
    }

    private func authorize(_ request: inout URLRequest) {
        request.setValue("\(sessionCookieName)=\(session.token)", forHTTPHeaderField: "Cookie")
    }

    private func request(_ path: String, query: [URLQueryItem] = [], body: [String: any Sendable]? = nil) -> URLRequest {
        var request = URLRequest(url: Self.endpoint(session.server, path, query: query))
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        if let body {
            request.httpMethod = "POST"
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try? JSONSerialization.data(withJSONObject: body)
        }
        authorize(&request)
        return request
    }

    private func perform(_ request: URLRequest) async throws -> Data {
        let (data, response) = try await Self.load(request, with: urlSession)
        guard (200..<300).contains(response.statusCode) else {
            throw APIError.from(status: response.statusCode, body: data)
        }
        return data
    }

    private func decode<T: Decodable>(_ type: T.Type, from request: URLRequest) async throws -> T {
        let data = try await perform(request)
        do {
            return try JSONDecoder().decode(type, from: data)
        } catch {
            throw APIError("Soprano sent an answer this app cannot read. Update the app or Soprano.", status: 0)
        }
    }

    private static func load(_ request: URLRequest, with urlSession: URLSession) async throws -> (Data, HTTPURLResponse) {
        do {
            let (data, response) = try await urlSession.data(for: request)
            guard let http = response as? HTTPURLResponse else { throw APIError.unreachable }
            return (data, http)
        } catch let error as APIError {
            throw error
        } catch {
            throw APIError.unreachable
        }
    }
}
