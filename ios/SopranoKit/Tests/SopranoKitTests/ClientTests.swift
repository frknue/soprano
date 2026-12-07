import Foundation
import Testing

@testable import SopranoKit

@Suite struct Pairing {
    @Test func aPairingLinkGivesTheServerAndTheCode() throws {
        let link = try #require(PairLink("https://mac.tail1234.ts.net:8443/pair#t=ZU3AEA5qRM43fBTzOSpnyitOF9oOSnXS6lPmRHvXzqI"))
        #expect(link.server.absoluteString == "https://mac.tail1234.ts.net:8443")
        #expect(link.code == "ZU3AEA5qRM43fBTzOSpnyitOF9oOSnXS6lPmRHvXzqI")
    }

    @Test func aLinkWithTextAroundItOrInAnAppLinkStillPairs() throws {
        let pasted = try #require(PairLink("Pair here: http://127.0.0.1:58652/pair#t=abc_DEF-123456789012 (expires in 5 min)"))
        #expect(pasted.server.absoluteString == "http://127.0.0.1:58652")
        #expect(pasted.code == "abc_DEF-123456789012")

        let inner = "https://mac.ts.net/pair#t=abcdefghijklmnop"
        let app = try #require(PairLink("soprano://pair?link=\(inner.addingPercentEncoding(withAllowedCharacters: .alphanumerics)!)"))
        #expect(app.server.absoluteString == "https://mac.ts.net")
        #expect(app.code == "abcdefghijklmnop")
    }

    @Test func textWithoutAServerOrCodeIsNoPairingLink() {
        #expect(PairLink("") == nil)
        #expect(PairLink("ZU3AEA5qRM43fBTzOSpnyitOF9oOSnXS6lPmRHvXzqI") == nil)
        #expect(PairLink("https://mac.ts.net/pair") == nil)
        #expect(PairLink("https://mac.ts.net/pair#t=<script>") == nil)
        #expect(PairLink("ftp://mac.ts.net/pair#t=abcdefghijklmnop") == nil)
    }

    @Test func theSessionTokenIsReadFromTheSetCookieHeader() {
        let header = "soprano_mobile_session=twYvQj6bcSxbIwdNYk_eP5yycp2XzsfcR_E9E1dKC6s; HttpOnly; SameSite=Strict; Path=/; Max-Age=31536000; Secure"
        #expect(sessionToken(fromSetCookie: header) == "twYvQj6bcSxbIwdNYk_eP5yycp2XzsfcR_E9E1dKC6s")
        #expect(sessionToken(fromSetCookie: "theme=dark, soprano_mobile_session=abc; Path=/") == "abc")
        #expect(sessionToken(fromSetCookie: "other_soprano_mobile_session=abc") == nil)
        #expect(sessionToken(fromSetCookie: "theme=dark") == nil)
    }
}

@Suite struct Client {
    let session = PairedSession(server: URL(string: "https://mac.ts.net:8443")!, token: "secret")

    @Test func threadIdsAreEscapedAsOnePathSegment() {
        #expect(SopranoClient.threadPath("pane-1:tab-1") == "/api/threads/pane-1%3Atab-1")
        #expect(SopranoClient.threadPath("a/b c") == "/api/threads/a%2Fb%20c")
        let url = SopranoClient.endpoint(
            session.server, SopranoClient.threadPath("pane-1:tab-1") + "/reply",
            query: [URLQueryItem(name: "turns", value: "0")])
        #expect(url.absoluteString == "https://mac.ts.net:8443/api/threads/pane-1%3Atab-1/reply?turns=0")
    }

    @Test func theLiveConnectionUpgradesOverTheSameServerWithTheSession() {
        let request = SopranoClient(session: session).liveRequest()
        #expect(request.url?.absoluteString == "wss://mac.ts.net:8443/api/ws")
        #expect(request.value(forHTTPHeaderField: "Cookie") == "soprano_mobile_session=secret")

        let local = SopranoClient(session: PairedSession(server: URL(string: "http://127.0.0.1:9000")!, token: "t"))
        #expect(local.liveRequest().url?.absoluteString == "ws://127.0.0.1:9000/api/ws")
    }

    @Test func failuresUseSopranosWordsAndFallBackToTheStatus() {
        #expect(APIError.from(status: 404, body: Data(#"{"error":"No such thread."}"#.utf8)).message == "No such thread.")
        #expect(APIError.from(status: 401, body: Data()).isUnauthorized)
        #expect(APIError.from(status: 502, body: Data()).message == APIError.unreachable.message)
        #expect(APIError.from(status: 500, body: Data("upstream timed out".utf8)).message == "upstream timed out")
        #expect(APIError.from(status: 500, body: Data("<html>Oops</html>".utf8)).message == "The request failed (500).")
    }

    @Test func actionsPostToTheirEndpointWithTheirBodies() {
        #expect(ThreadAction.reply("hi").path == "reply")
        #expect(ThreadAction.approve(optionID: "allow").body["option_id"] as? String == "allow")
        #expect(ThreadAction.answer(["q": ["a", "b"]]).path == "input")
        #expect((ThreadAction.answer(["q": ["a", "b"]]).body["answers"] as? [String: [String]])?["q"] == ["a", "b"])
        #expect(ThreadAction.declineInput.path == "decline-input")
        #expect(ThreadAction.setOption(id: "model", value: "x").path == "option")
        #expect(ThreadAction.cancel.body.isEmpty)
    }
}
