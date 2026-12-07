// Pairing: the link Soprano shows as a QR code in Settings ▸ Mobile, and the session it grants.

import Foundation

/// A pairing link (`https://<mac>.<tailnet>.ts.net:8443/pair#t=<code>`): which Soprano to talk to
/// and the single-use code that pairs this phone with it.
public struct PairLink: Sendable, Hashable {
    /// Scheme, host and port only.
    public var server: URL
    public var code: String

    public init(server: URL, code: String) {
        self.server = server
        self.code = code
    }

    /// The link in `input`: a pasted or scanned pairing link, possibly with text around it, or a
    /// `soprano://pair?link=<pairing link>` URL. Nil when there is none.
    public init?(_ input: String) {
        let text = input.trimmingCharacters(in: .whitespacesAndNewlines)
        if let url = URL(string: text), url.scheme == "soprano",
            let inner = URLComponents(url: url, resolvingAgainstBaseURL: false)?
                .queryItems?.first(where: { $0.name == "link" })?.value
        {
            self.init(inner)
            return
        }
        guard let range = text.range(of: #"https?://\S+"#, options: [.regularExpression, .caseInsensitive]),
            let components = URLComponents(string: String(text[range])),
            let scheme = components.scheme?.lowercased(), let host = components.host, !host.isEmpty
        else { return nil }
        let parameters = [components.fragment, components.query].compactMap { $0 }.joined(separator: "&")
        let code = parameters.split(separator: "&").lazy
            .compactMap { pair -> String? in
                let parts = pair.split(separator: "=", maxSplits: 1)
                guard parts.count == 2, parts[0] == "t" else { return nil }
                return String(parts[1]).removingPercentEncoding
            }
            .first
        guard let code, !code.isEmpty,
            code.range(of: #"^[A-Za-z0-9_\-]+={0,2}$"#, options: .regularExpression) != nil
        else { return nil }
        var server = URLComponents()
        server.scheme = scheme
        server.host = host
        server.port = components.port
        guard let url = server.url else { return nil }
        self.init(server: url, code: code)
    }
}

/// This phone's pairing with one Soprano: where it is and the session token it issued.
public struct PairedSession: Codable, Sendable, Hashable {
    public var server: URL
    public var token: String
    /// The computer's name when the session was made; the inbox shows the current one.
    public var hostName: String

    public init(server: URL, token: String, hostName: String = "") {
        self.server = server
        self.token = token
        self.hostName = hostName
    }
}

/// The name of the cookie Soprano keeps a paired device's session in.
public let sessionCookieName = "soprano_mobile_session"

/// The session token in a `Set-Cookie` header (several cookies may be joined by commas).
public func sessionToken(fromSetCookie header: String) -> String? {
    let marker = "\(sessionCookieName)="
    var rest = Substring(header)
    while let range = rest.range(of: marker) {
        let atStart = range.lowerBound == rest.startIndex
            || [",", " ", ";"].contains(rest[rest.index(before: range.lowerBound)])
        let value = rest[range.upperBound...].prefix { $0 != ";" && $0 != "," }
            .trimmingCharacters(in: .whitespaces)
        if atStart && !value.isEmpty { return value }
        rest = rest[range.upperBound...]
    }
    return nil
}

/// Where the paired session is kept between launches.
public protocol SessionStore: Sendable {
    func load() -> PairedSession?
    func save(_ session: PairedSession?)
}

/// A session store that forgets on quit: tests and previews.
public final class MemorySessionStore: SessionStore, @unchecked Sendable {
    private let lock = NSLock()
    private var session: PairedSession?

    public init(_ session: PairedSession? = nil) {
        self.session = session
    }

    public func load() -> PairedSession? {
        lock.withLock { session }
    }

    public func save(_ session: PairedSession?) {
        lock.withLock { self.session = session }
    }
}
