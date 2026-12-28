// Records the microphone and transcribes it on this Mac with Apple's speech model.
//
//   SopranoDictation record             records until `stop` arrives on stdin, then transcribes.
//                                       A closed stdin discards the recording.
//   SopranoDictation transcribe <file>  transcribes an audio file.
//
// Each stdout line is one JSON event: `recording`, `level` (value 0…1), `downloading`,
// `ready` (models are there), `transcribing`, `text` (value) or `error` (code, value). `text` and `error` are the last.
// Read by crates/soprano-chat-ui/src/dictation.rs.

import AVFoundation
import Foundation
import Speech

struct Failure: Error {
    let code: String
    let message: String
}

func emit(_ event: String, _ fields: [String: Any] = [:]) {
    var line = fields
    line["event"] = event
    guard var data = try? JSONSerialization.data(withJSONObject: line) else { return }
    data.append(0x0A)
    // Soprano went away: nobody is left to dictate to.
    do { try FileHandle.standardOutput.write(contentsOf: data) } catch { exit(0) }
}

// MARK: Transcribing

/// One transcriber per language the person uses on this Mac, most preferred first. The model
/// knows one language at a time, so each hears the recording and the most confident one wins.
func preferredLocales() async throws -> [Locale] {
    guard SpeechTranscriber.isAvailable else {
        throw Failure(code: "unavailable", message: "Voice input is not available on this Mac.")
    }
    var languages = Set<String>()
    var locales: [Locale] = []
    for identifier in Locale.preferredLanguages {
        let wanted = Locale(identifier: identifier)
        guard let language = wanted.language.languageCode?.identifier, !languages.contains(language),
            let locale = await SpeechTranscriber.supportedLocale(equivalentTo: wanted)
        else { continue }
        languages.insert(language)
        locales.append(locale)
        if locales.count == 3 { break }
    }
    if locales.isEmpty {
        throw Failure(code: "unsupported-language", message: "Voice input does not support this Mac's languages.")
    }
    return locales
}

func makeTranscriber(_ locale: Locale) -> SpeechTranscriber {
    SpeechTranscriber(
        locale: locale, transcriptionOptions: [], reportingOptions: [],
        attributeOptions: [.transcriptionConfidence])
}

/// Downloads the languages' models where they are missing, and returns the usable languages.
func prepare() async throws -> [Locale] {
    var ready: [Locale] = []
    var problem: Error?
    for locale in try await preferredLocales() {
        do {
            let transcriber = makeTranscriber(locale)
            if await AssetInventory.status(forModules: [transcriber]) != .installed,
                let request = try await AssetInventory.assetInstallationRequest(supporting: [transcriber])
            {
                emit("downloading")
                try await request.downloadAndInstall()
            }
            ready.append(locale)
        } catch {
            problem = error
        }
    }
    if ready.isEmpty, let problem { throw problem }
    return ready
}

struct Transcript {
    var text = ""
    var confidence = 0.0
}

func transcribe(_ url: URL, _ locale: Locale) async throws -> Transcript {
    let file = try AVAudioFile(forReading: url)
    let transcriber = makeTranscriber(locale)
    let analyzer = SpeechAnalyzer(modules: [transcriber])
    let collector = Task {
        var parts: [String] = []
        var weighted = 0.0
        var characters = 0
        for try await result in transcriber.results where result.isFinal {
            let part = String(result.text.characters).trimmingCharacters(in: .whitespacesAndNewlines)
            if !part.isEmpty { parts.append(part) }
            for run in result.text.runs {
                guard let confidence = run.transcriptionConfidence else { continue }
                let length = result.text[run.range].characters.count
                weighted += confidence * Double(length)
                characters += length
            }
        }
        return Transcript(
            text: parts.joined(separator: " "),
            confidence: characters == 0 ? 0 : weighted / Double(characters))
    }
    do {
        if let end = try await analyzer.analyzeSequence(from: file) {
            try await analyzer.finalizeAndFinish(through: end)
        } else {
            await analyzer.cancelAndFinishNow()
        }
    } catch {
        collector.cancel()
        await analyzer.cancelAndFinishNow()
        throw error
    }
    return try await collector.value
}

/// The recording as text in whichever language fits it best; the preferred one wins a tie.
func bestTranscript(_ url: URL, _ locales: [Locale]) async throws -> String {
    var best = Transcript()
    var problem: Error?
    var heard = false
    for locale in locales {
        do {
            let transcript = try await transcribe(url, locale)
            heard = true
            if ProcessInfo.processInfo.environment["SOPRANO_DICTATION_DEBUG"] != nil {
                FileHandle.standardError.write(
                    Data("\(locale.identifier) \(transcript.confidence) \(transcript.text)\n".utf8))
            }
            if !transcript.text.isEmpty, best.text.isEmpty || transcript.confidence > best.confidence {
                best = transcript
            }
        } catch {
            problem = error
        }
    }
    if !heard, let problem { throw problem }
    return best.text
}

// MARK: Recording

/// Set by the stdin reader once `stop` arrived.
final class StopFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var stopped = false
    var isSet: Bool { lock.withLock { stopped } }
    func set() { lock.withLock { stopped = true } }
}

func record() async throws {
    guard await AVCaptureDevice.requestAccess(for: .audio) else {
        throw Failure(
            code: "microphone-denied",
            message: "Allow Soprano to use the microphone in System Settings ▸ Privacy & Security ▸ Microphone.")
    }
    // Removed however this process ends: all paths go through `exit`.
    recordingURL = FileManager.default.temporaryDirectory
        .appendingPathComponent("soprano-dictation-\(UUID().uuidString).wav")
    atexit { removeRecording() }

    let stop = StopFlag()
    Thread.detachNewThread {
        while let line = readLine() {
            if line == "stop" { stop.set() }
        }
        // Closed, before `stop` or while transcribing: discarded.
        exit(0)
    }

    let recorder = try AVAudioRecorder(
        url: recordingURL!,
        settings: [
            AVFormatIDKey: kAudioFormatLinearPCM, AVSampleRateKey: 16_000, AVNumberOfChannelsKey: 1,
            AVLinearPCMBitDepthKey: 16, AVLinearPCMIsFloatKey: false,
        ])
    recorder.isMeteringEnabled = true
    // A forgotten recording ends by itself after half an hour.
    guard recorder.record(forDuration: 30 * 60) else {
        throw Failure(code: "failed", message: "The microphone could not start.")
    }
    emit("recording")
    let locales = Task {
        let locales = try await prepare()
        emit("ready")
        return locales
    }
    while !stop.isSet && recorder.isRecording {
        try await Task.sleep(for: .milliseconds(80))
        recorder.updateMeters()
        // -50 dB (a quiet room) … 0 dB as 0 … 1.
        let level = max(0, min(1, (Double(recorder.averagePower(forChannel: 0)) + 50) / 50))
        emit("level", ["value": level])
    }
    recorder.stop()
    emit("transcribing")
    let text = try await bestTranscript(recordingURL!, try await locales.value)
    emit("text", ["value": text])
}

nonisolated(unsafe) var recordingURL: URL?

func removeRecording() {
    if let recordingURL { try? FileManager.default.removeItem(at: recordingURL) }
}

@main
struct SopranoDictation {
    static func main() async {
        let arguments = Array(CommandLine.arguments.dropFirst())
        do {
            switch (arguments.first, arguments.count) {
            case ("record", 1):
                try await record()
            case ("transcribe", 2):
                let text = try await bestTranscript(URL(fileURLWithPath: arguments[1]), try await prepare())
                emit("text", ["value": text])
            default:
                FileHandle.standardError.write(Data("Usage: SopranoDictation record | transcribe <file>\n".utf8))
                exit(64)
            }
            exit(0)
        } catch let failure as Failure {
            emit("error", ["code": failure.code, "value": failure.message])
        } catch {
            emit("error", ["code": "failed", "value": error.localizedDescription])
        }
        exit(1)
    }
}
