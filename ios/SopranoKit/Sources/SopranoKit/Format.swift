// Durations, relative times and status pills as the desktop and the PWA show them.

import Foundation

public enum Format {
    /// Live working duration: `Ns`, `Nm`, `Hh Mm`.
    public static func compactDuration(ms: Int64) -> String {
        let seconds = max(0, ms / 1000)
        if seconds < 60 { return "\(seconds)s" }
        if seconds < 3600 { return "\(seconds / 60)m" }
        return "\(seconds / 3600)h \((seconds % 3600) / 60)m"
    }

    /// A finished turn's duration ("Worked for 1m 12s").
    public static func turnDuration(ms: Int64) -> String {
        let interval = Double(ms) / 1000
        if interval < 1 { return "\(max(0, ms))ms" }
        if interval < 10 { return String(format: "%.1fs", (interval * 10).rounded() / 10) }
        let seconds = Int64(interval)
        if seconds < 60 { return "\(seconds)s" }
        var parts: [String] = []
        let hours = seconds / 3600
        let minutes = (seconds % 3600) / 60
        let rest = seconds % 60
        if hours > 0 { parts.append("\(hours)h") }
        if minutes > 0 { parts.append("\(minutes)m") }
        if rest > 0 { parts.append("\(rest)s") }
        return parts.joined(separator: " ")
    }

    /// The inbox's relative time: `now`, `Nm`, `Nh`, `Nd`; empty without a time.
    public static func relativeTime(ms: Int64, now: Int64) -> String {
        guard ms > 0 else { return "" }
        let seconds = (now - ms) / 1000
        if seconds < 60 { return "now" }
        if seconds < 3600 { return "\(seconds / 60)m" }
        if seconds < 86400 { return "\(seconds / 3600)h" }
        return "\(seconds / 86400)d"
    }

    public static func nowMs(_ date: Date = Date()) -> Int64 {
        Int64((date.timeIntervalSince1970 * 1000).rounded())
    }
}

/// A status pill's color: the theme token of the same name.
public enum PillTone: String, Sendable {
    case working, approval, input, failed, done, muted
}

/// The status pill of a thread, as the desktop shows it.
public struct Pill: Sendable, Hashable {
    public var tone: PillTone
    public var label: String
    /// Working since then: the pill counts up.
    public var sinceMs: Int64?

    public init(tone: PillTone, label: String, sinceMs: Int64? = nil) {
        self.tone = tone
        self.label = label
        self.sinceMs = sinceMs
    }
}

extension ThreadSummary {
    /// The status pill; nil for an idle agent, which shows a relative time instead.
    public var pill: Pill? {
        switch status {
        case "running":
            return Pill(tone: .working, label: "Working", sinceMs: sinceMs > 0 ? sinceMs : nil)
        case "starting":
            return Pill(tone: .working, label: "Starting")
        case "waiting":
            switch waitingReason {
            case "approval": return Pill(tone: .approval, label: "Approval")
            case "turn": return Pill(tone: .done, label: "Done")
            default: return Pill(tone: .input, label: "Input")
            }
        case "error":
            return Pill(tone: .failed, label: "Failed")
        case "stopped":
            return Pill(tone: .muted, label: "Stopped")
        default:
            return needsAttention ? Pill(tone: .done, label: "Done") : nil
        }
    }

    /// The inbox filter: title, project, agent or branch contains `query` (lowercased).
    public func matches(_ query: String) -> Bool {
        [title, project, profileName, branch ?? ""].contains { $0.lowercased().contains(query) }
    }
}
