import AVFoundation
import Foundation
import Observation
import Speech

/// On-device / Apple Speech dictation controller for the composer and new thread prompt.
@MainActor
@Observable
final class VoiceDictation {
    private(set) var isRecording = false
    private(set) var liveText = ""
    private(set) var error: String?

    @ObservationIgnored private let audioEngine = AVAudioEngine()
    @ObservationIgnored private var request: SFSpeechAudioBufferRecognitionRequest?
    @ObservationIgnored private var recognitionTask: SFSpeechRecognitionTask?
    @ObservationIgnored private var onUpdate: ((String) -> Void)?

    func toggle(onUpdate: @escaping (String) -> Void) {
        if isRecording {
            stop()
        } else {
            Task { await start(onUpdate: onUpdate) }
        }
    }

    func stop() {
        guard isRecording || recognitionTask != nil else { return }
        audioEngine.stop()
        audioEngine.inputNode.removeTap(onBus: 0)
        request?.endAudio()
        request = nil
        recognitionTask?.cancel()
        recognitionTask = nil
        isRecording = false
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }

    private func start(onUpdate: @escaping (String) -> Void) async {
        error = nil
        let speechStatus = await withCheckedContinuation { continuation in
            SFSpeechRecognizer.requestAuthorization { status in
                continuation.resume(returning: status)
            }
        }
        guard speechStatus == .authorized else {
            error = "Allow Speech Recognition in Settings ▸ Soprano to dictate."
            return
        }
        let micAllowed = await AVAudioApplication.requestRecordPermission()
        guard micAllowed else {
            error = "Allow Microphone access in Settings ▸ Soprano to dictate."
            return
        }
        guard let recognizer = SFSpeechRecognizer(), recognizer.isAvailable else {
            error = "Speech recognition is not available right now."
            return
        }

        stop()
        self.onUpdate = onUpdate
        liveText = ""

        do {
            let session = AVAudioSession.sharedInstance()
            try session.setCategory(.record, mode: .measurement, options: .duckOthers)
            try session.setActive(true, options: .notifyOthersOnDeactivation)

            let recognitionRequest = SFSpeechAudioBufferRecognitionRequest()
            recognitionRequest.shouldReportPartialResults = true
            recognitionRequest.addsPunctuation = true
            if recognizer.supportsOnDeviceRecognition {
                recognitionRequest.requiresOnDeviceRecognition = true
            }
            request = recognitionRequest

            let inputNode = audioEngine.inputNode
            let format = inputNode.outputFormat(forBus: 0)
            inputNode.removeTap(onBus: 0)
            inputNode.installTap(onBus: 0, bufferSize: 1024, format: format) { [weak recognitionRequest] buffer, _ in
                recognitionRequest?.append(buffer)
            }

            audioEngine.prepare()
            try audioEngine.start()
            isRecording = true

            recognitionTask = recognizer.recognitionTask(with: recognitionRequest) { [weak self] result, err in
                let text = result?.bestTranscription.formattedString
                let isFinal = result?.isFinal == true
                let errorMessage = err?.localizedDescription
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    if let text, !text.isEmpty {
                        self.liveText = text
                        self.onUpdate?(text)
                    }
                    if isFinal || errorMessage != nil {
                        if let errorMessage, self.isRecording {
                            self.error = errorMessage
                        }
                        self.stop()
                    }
                }
            }
        } catch {
            self.error = "Could not start dictation: \(error.localizedDescription)"
            stop()
        }
    }
}
