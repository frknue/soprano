import SopranoKit
import SwiftUI
import WebKit

/// Discovers listening localhost dev servers on the host computer and opens them inside an
/// authenticated WKWebView over Soprano's Tailscale Serve HTTPS proxy (`/preview/<port>/`).
struct PreviewView: View {
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @State private var ports: [PreviewPort] = []
    @State private var customPort = ""
    @State private var loading = false
    @State private var activePort: Int?

    var body: some View {
        NavigationStack {
            List {
                Section("Open a localhost port") {
                    HStack(spacing: 8) {
                        TextField("Port (e.g. 3000, 5173)", text: $customPort)
                            .keyboardType(.numberPad)
                        Button("Open") {
                            if let port = Int(customPort.trimmingCharacters(in: .whitespaces)), port >= 1024, port <= 65535 {
                                activePort = port
                            } else {
                                toasts.show("Enter a port between 1024 and 65535.", isError: true)
                            }
                        }
                        .buttonStyle(QuietButtonStyle(compact: true))
                    }
                }
                .listRowBackground(palette.popover)

                Section {
                    if loading && ports.isEmpty {
                        Placeholder(loading: true, message: "Scanning listening ports…")
                            .listRowBackground(Color.clear)
                    } else if ports.isEmpty {
                        Placeholder(
                            systemImage: "globe",
                            message: "No local dev servers detected right now. Start one on your computer and pull to refresh."
                        )
                        .listRowBackground(Color.clear)
                    } else {
                        ForEach(ports) { entry in
                            Button {
                                activePort = entry.port
                            } label: {
                                HStack(spacing: 10) {
                                    Image(systemName: "safari")
                                        .foregroundStyle(palette.accent)
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text("localhost:\(entry.port)")
                                            .font(.body.weight(.medium).monospaced())
                                            .foregroundStyle(palette.foreground)
                                        if !entry.process.isEmpty {
                                            Text(entry.process)
                                                .font(.caption)
                                                .foregroundStyle(palette.muted)
                                        }
                                    }
                                    Spacer()
                                    Image(systemName: "chevron.right")
                                        .font(.caption)
                                        .foregroundStyle(palette.dim)
                                }
                            }
                            .listRowBackground(palette.popover)
                        }
                    }
                } header: {
                    Text("Detected dev servers").textCase(nil)
                }
            }
            .listStyle(.insetGrouped)
            .scrollContentBackground(.hidden)
            .background(palette.background.ignoresSafeArea())
            .refreshable { await loadPorts() }
            .navigationTitle("Preview")
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button {
                        router.showsSettings = true
                    } label: {
                        Image(systemName: "gearshape")
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        Task { await loadPorts() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .disabled(loading)
                }
            }
            .task { await loadPorts() }
            .fullScreenCover(isPresented: Binding(
                get: { activePort != nil },
                set: { if !$0 { activePort = nil } }
            )) {
                if let port = activePort, let session = model.session {
                    LocalhostPreviewModal(port: port, session: session)
                        .environment(\.palette, palette)
                }
            }
        }
    }

    private func loadPorts() async {
        loading = true
        if let found = try? await model.withService({ try await $0.previewPorts() }) {
            ports = found
        }
        loading = false
    }
}

struct LocalhostPreviewModal: View {
    let port: Int
    let session: PairedSession
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var reloadTrigger = 0

    private var url: URL {
        var components = URLComponents(url: session.server, resolvingAgainstBaseURL: false)!
        components.percentEncodedPath = "/preview/\(port)/"
        return components.url!
    }

    var body: some View {
        NavigationStack {
            AuthenticatedWebView(url: url, session: session, reloadTrigger: reloadTrigger)
                .ignoresSafeArea(edges: .bottom)
                .navigationTitle("localhost:\(port)")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Done") { dismiss() }
                    }
                    ToolbarItem(placement: .topBarTrailing) {
                        Button {
                            reloadTrigger += 1
                        } label: {
                            Image(systemName: "arrow.clockwise")
                        }
                    }
                }
        }
    }
}

struct AuthenticatedWebView: UIViewRepresentable {
    let url: URL
    let session: PairedSession
    let reloadTrigger: Int

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        let webView = WKWebView(frame: .zero, configuration: config)
        webView.allowsBackForwardNavigationGestures = true
        if let host = session.server.host(),
            let cookie = HTTPCookie(properties: [
                .domain: host,
                .path: "/",
                .name: sessionCookieName,
                .value: session.token,
                .secure: session.server.scheme == "https" ? "TRUE" : "FALSE",
            ])
        {
            config.websiteDataStore.httpCookieStore.setCookie(cookie) {
                webView.load(URLRequest(url: url))
            }
        } else {
            webView.load(URLRequest(url: url))
        }
        context.coordinator.lastReload = reloadTrigger
        return webView
    }

    func updateUIView(_ webView: WKWebView, context: Context) {
        if context.coordinator.lastReload != reloadTrigger {
            context.coordinator.lastReload = reloadTrigger
            webView.reload()
        }
    }

    final class Coordinator {
        var lastReload = 0
    }
}
