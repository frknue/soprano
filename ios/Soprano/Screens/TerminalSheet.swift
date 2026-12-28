import Foundation
import Observation
import SopranoKit
import SwiftUI

/// Live interactive remote shell connected to Soprano's `/api/terminal/ws` PTY endpoint.
struct TerminalSheet: View {
    let cwd: String
    let title: String
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var controller = RemoteTerminalController()
    @State private var commandInput = ""
    @FocusState private var inputFocused: Bool

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                ScrollViewReader { proxy in
                    ScrollView([.vertical, .horizontal]) {
                        Text(controller.renderedOutput(palette: palette))
                            .font(.system(.caption, design: .monospaced))
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(12)
                            .id("terminal-bottom")
                    }
                    .defaultScrollAnchor(.bottomLeading)
                    .background(palette.canvas)
                    .onChange(of: controller.revision) { _, _ in
                        proxy.scrollTo("terminal-bottom", anchor: .bottomLeading)
                    }
                }

                Divider().overlay(palette.border)

                // Quick developer keys bar (Ctrl+C, Tab, Esc, arrows, Clear)
                ScrollView(.horizontal) {
                    HStack(spacing: 8) {
                        keyButton("Ctrl+C") { controller.send("\u{03}") }
                        keyButton("Ctrl+D") { controller.send("\u{04}") }
                        keyButton("Ctrl+Z") { controller.send("\u{1A}") }
                        keyButton("Tab") { controller.send("\t") }
                        keyButton("Esc") { controller.send("\u{1B}") }
                        keyButton("↑") { controller.send("\u{1B}[A") }
                        keyButton("↓") { controller.send("\u{1B}[B") }
                        keyButton("Clear") { controller.clear() }
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                }
                .scrollIndicators(.hidden)
                .background(palette.background)

                HStack(spacing: 8) {
                    TextField("Command or input…", text: $commandInput)
                        .font(.mono)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .submitLabel(.send)
                        .focused($inputFocused)
                        .onSubmit { sendLine() }
                        .fieldStyle()

                    Button {
                        sendLine()
                    } label: {
                        Image(systemName: "return")
                            .font(.body.weight(.semibold))
                            .foregroundStyle(palette.solidForeground)
                            .frame(width: 40, height: 40)
                            .background(palette.solid, in: RoundedRectangle(cornerRadius: 10))
                    }
                    .disabled(!controller.isConnected)
                }
                .padding(.horizontal, 12)
                .padding(.bottom, 10)
                .background(palette.background)
            }
            .background(palette.canvas.ignoresSafeArea())
            .navigationTitle("Terminal · \(title)")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    HStack(spacing: 6) {
                        Circle()
                            .fill(controller.isConnected ? palette.done : palette.approval)
                            .frame(width: 8, height: 8)
                        Button {
                            connect()
                        } label: {
                            Image(systemName: "arrow.clockwise")
                        }
                        .accessibilityLabel("Reconnect terminal")
                    }
                }
            }
            .onAppear {
                connect()
                inputFocused = true
            }
            .onDisappear { controller.disconnect() }
        }
    }

    private func keyButton(_ label: String, action: @escaping () -> Void) -> some View {
        Button(label, action: action)
            .font(.caption.weight(.medium).monospaced())
            .foregroundStyle(palette.foreground)
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(palette.raised, in: RoundedRectangle(cornerRadius: 8))
            .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(palette.border))
            .disabled(!controller.isConnected)
    }

    private func sendLine() {
        let payload = commandInput
        commandInput = ""
        controller.send(payload + "\r")
    }

    private func connect() {
        Task {
            if let req = try? await model.withService({ $0.terminalRequest(cwd: cwd, cols: 90, rows: 32) }) {
                controller.connect(request: req)
            }
        }
    }
}

@MainActor
@Observable
final class RemoteTerminalController {
    private(set) var isConnected = false
    private(set) var revision = 0
    private(set) var rawLog = ""

    @ObservationIgnored private var task: URLSessionWebSocketTask?
    @ObservationIgnored private var receiveTask: Task<Void, Never>?
    private let maxChars = 64_000

    func connect(request: URLRequest) {
        disconnect()
        rawLog = ""
        let socket = URLSession.soprano.webSocketTask(with: request)
        task = socket
        socket.resume()
        isConnected = true
        receiveTask = Task { [weak self] in
            while !Task.isCancelled {
                do {
                    let message = try await socket.receive()
                    guard let self else { break }
                    let text: String?
                    switch message {
                    case .string(let s): text = s
                    case .data(let d): text = String(data: d, encoding: .utf8)
                    @unknown default: text = nil
                    }
                    if let text, let data = text.data(using: .utf8),
                        let event = try? JSONDecoder().decode(TerminalServerEvent.self, from: data)
                    {
                        self.handle(event)
                    }
                } catch {
                    self?.isConnected = false
                    break
                }
            }
        }
    }

    func send(_ text: String) {
        guard let task, isConnected else { return }
        let payload: [String: String] = ["type": "input", "data": text]
        guard let data = try? JSONSerialization.data(withJSONObject: payload),
            let str = String(data: data, encoding: .utf8)
        else { return }
        task.send(.string(str)) { _ in }
    }

    func clear() {
        rawLog = ""
        revision += 1
        send("\u{0C}")
    }

    func disconnect() {
        receiveTask?.cancel()
        receiveTask = nil
        task?.cancel(with: .normalClosure, reason: nil)
        task = nil
        isConnected = false
    }

    private func handle(_ event: TerminalServerEvent) {
        switch event {
        case .output(let chunk):
            append(chunk)
        case .exit(let code):
            append("\n[Process exited with code \(code)]\n")
            isConnected = false
        case .error(let msg):
            append("\n[Error: \(msg)]\n")
            isConnected = false
        case .unknown:
            break
        }
    }

    private func append(_ chunk: String) {
        // Handle clear screen ESC[2J cleanly
        if chunk.contains("\u{1B}[2J") {
            let parts = chunk.components(separatedBy: "\u{1B}[2J")
            rawLog = parts.last ?? ""
        } else {
            rawLog.append(chunk)
        }
        if rawLog.count > maxChars {
            rawLog = String(rawLog.suffix(maxChars))
        }
        revision += 1
    }

    /// Parses basic ANSI SGR colors and strips control sequences into a clean AttributedString.
    func renderedOutput(palette: Palette) -> AttributedString {
        var result = AttributedString()
        var currentColor = palette.foreground
        var isBold = false
        let scalars = Array(rawLog.unicodeScalars)
        var i = 0
        var buf = ""

        func flush() {
            guard !buf.isEmpty else { return }
            var part = AttributedString(buf)
            part.foregroundColor = currentColor
            if isBold { part.inlinePresentationIntent = .stronglyEmphasized }
            result.append(part)
            buf = ""
        }

        while i < scalars.count {
            let s = scalars[i]
            if s == "\u{1B}" {
                flush()
                if i + 1 < scalars.count && scalars[i + 1] == "[" {
                    i += 2
                    var params = ""
                    while i < scalars.count && !(scalars[i].value >= 0x40 && scalars[i].value <= 0x7E) {
                        params.unicodeScalars.append(scalars[i])
                        i += 1
                    }
                    let cmd = i < scalars.count ? scalars[i] : "m"
                    if i < scalars.count { i += 1 }
                    if cmd == "m" {
                        let codes = params.split(separator: ";").compactMap { Int($0) }
                        for code in (codes.isEmpty ? [0] : codes) {
                            switch code {
                            case 0:
                                currentColor = palette.foreground
                                isBold = false
                            case 1: isBold = true
                            case 2, 90: currentColor = palette.dim
                            case 31, 91: currentColor = palette.failed
                            case 32, 92: currentColor = palette.done
                            case 33, 93: currentColor = palette.approval
                            case 34, 94, 36, 96: currentColor = palette.accent
                            case 35, 95: currentColor = palette.input
                            case 37, 39, 97: currentColor = palette.foreground
                            default: break
                            }
                        }
                    }
                    continue
                } else if i + 1 < scalars.count && scalars[i + 1] == "]" {
                    // OSC sequence terminated by BEL or ST
                    i += 2
                    while i < scalars.count && scalars[i] != "\u{07}" {
                        if scalars[i] == "\u{1B}" && i + 1 < scalars.count && scalars[i + 1] == "\\" {
                            i += 1
                            break
                        }
                        i += 1
                    }
                    if i < scalars.count { i += 1 }
                    continue
                }
                i += 1
                continue
            } else if s == "\r" {
                if i + 1 < scalars.count && scalars[i + 1] == "\n" {
                    i += 1
                    continue
                }
                i += 1
                continue
            } else if s == "\u{08}" {
                if !buf.isEmpty { buf.removeLast() }
                i += 1
                continue
            }
            buf.unicodeScalars.append(s)
            i += 1
        }
        flush()
        return result.characters.isEmpty ? AttributedString("Connecting to shell…") : result
    }
}
