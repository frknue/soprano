import AVFoundation
import Foundation
import Observation
import SwiftUI

/// Speaks assistant messages aloud via AVSpeechSynthesizer with play/pause and speed controls.
@MainActor
@Observable
final class ReadAloud: NSObject, AVSpeechSynthesizerDelegate {
    private(set) var activeID: String?
    private(set) var preview: String = ""
    private(set) var isPaused = false
    var rateMultiplier: Float = 1.0

    var isActive: Bool { activeID != nil }

    @ObservationIgnored private let synthesizer = AVSpeechSynthesizer()
    @ObservationIgnored private var currentText = ""

    override init() {
        super.init()
        synthesizer.delegate = self
    }

    func speak(id: String, markdown: String) {
        if activeID == id {
            togglePause()
            return
        }
        let plain = Self.stripMarkdown(markdown)
        guard !plain.isEmpty else { return }
        stop()
        activeID = id
        currentText = plain
        preview = String(plain.prefix(80))
        isPaused = false
        startSpeaking(plain)
    }

    func togglePause() {
        guard isActive else { return }
        if isPaused {
            synthesizer.continueSpeaking()
            isPaused = false
        } else {
            synthesizer.pauseSpeaking(at: .word)
            isPaused = true
        }
    }

    func cycleRate() {
        let steps: [Float] = [1.0, 1.25, 1.5, 2.0]
        let next = steps.first { $0 > rateMultiplier + 0.05 } ?? steps[0]
        rateMultiplier = next
        if isActive, !currentText.isEmpty {
            let wasID = activeID
            synthesizer.stopSpeaking(at: .immediate)
            activeID = wasID
            isPaused = false
            startSpeaking(currentText)
        }
    }

    func stop() {
        synthesizer.stopSpeaking(at: .immediate)
        activeID = nil
        preview = ""
        currentText = ""
        isPaused = false
    }

    private func startSpeaking(_ text: String) {
        let session = AVAudioSession.sharedInstance()
        try? session.setCategory(.playback, mode: .spokenAudio, options: [.duckOthers])
        try? session.setActive(true)
        let utterance = AVSpeechUtterance(string: text)
        utterance.rate = min(
            AVSpeechUtteranceMaximumSpeechRate,
            AVSpeechUtteranceDefaultSpeechRate * (0.85 + 0.25 * rateMultiplier)
        )
        synthesizer.speak(utterance)
    }

    nonisolated func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didFinish utterance: AVSpeechUtterance) {
        Task { @MainActor in
            self.activeID = nil
            self.preview = ""
            self.isPaused = false
        }
    }

    nonisolated func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didCancel utterance: AVSpeechUtterance) {
        // Handled explicitly by stop() / cycleRate().
    }

    /// Strips fenced code blocks and inline Markdown markers so speech sounds natural.
    static func stripMarkdown(_ markdown: String) -> String {
        var text = markdown
        text = text.replacingOccurrences(of: #"```[\s\S]*?```"#, with: " Code block omitted. ", options: .regularExpression)
        text = text.replacingOccurrences(of: #"`([^`]+)`"#, with: "$1", options: .regularExpression)
        text = text.replacingOccurrences(of: #"\[([^\]]+)\]\([^\)]+\)"#, with: "$1", options: .regularExpression)
        text = text.replacingOccurrences(of: #"[*_~#>]+"#, with: "", options: .regularExpression)
        text = text.replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression)
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

struct ReadAloudBar: View {
    let reader: ReadAloud
    @Environment(\.palette) private var palette

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "waveform")
                .foregroundStyle(palette.accent)
            Text(reader.preview)
                .font(.caption)
                .foregroundStyle(palette.foreground)
                .lineLimit(1)
            Spacer(minLength: 4)
            Button {
                reader.cycleRate()
            } label: {
                Text(rateLabel)
                    .font(.caption.weight(.semibold).monospacedDigit())
                    .foregroundStyle(palette.muted)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .background(palette.raised, in: Capsule())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Playback speed \(rateLabel)")

            Button {
                reader.togglePause()
            } label: {
                Image(systemName: reader.isPaused ? "play.fill" : "pause.fill")
                    .font(.subheadline)
                    .foregroundStyle(palette.foreground)
                    .frame(width: 28, height: 28)
            }
            .buttonStyle(.plain)
            .accessibilityLabel(reader.isPaused ? "Resume reading" : "Pause reading")

            Button {
                reader.stop()
            } label: {
                Image(systemName: "xmark")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(palette.muted)
                    .frame(width: 28, height: 28)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Stop reading")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(palette.popover, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(palette.border))
    }

    private var rateLabel: String {
        reader.rateMultiplier == floor(reader.rateMultiplier)
            ? "\(Int(reader.rateMultiplier))x"
            : String(format: "%.2gx", reader.rateMultiplier)
    }
}
