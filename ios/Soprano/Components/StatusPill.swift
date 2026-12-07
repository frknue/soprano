import SopranoKit
import SwiftUI

/// A thread's status pill as the desktop draws it (Working with its duration, Approval, Input,
/// Failed, Done); nil for an idle agent.
struct StatusPill: View {
    let pill: Pill
    @Environment(\.palette) private var palette

    var body: some View {
        let color = palette.tone(pill.tone)
        HStack(spacing: 4) {
            if pill.tone == .working { Spinner(size: 11, color: color) }
            Text(pill.label)
            if let since = pill.sinceMs {
                LiveDuration(sinceMs: since).opacity(0.85)
            }
        }
        .font(.caption.weight(.medium))
        .monospacedDigit()
        .foregroundStyle(color)
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(pill.tone == .muted ? palette.raised : color.opacity(0.14), in: Capsule())
        .fixedSize()
    }
}

/// A counting-up duration ("4m"), redrawn once a second.
struct LiveDuration: View {
    let sinceMs: Int64

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            Text(Format.compactDuration(ms: Format.nowMs(context.date) - sinceMs))
        }
    }
}

/// The inbox's relative time ("now", "5m", "2h").
struct RelativeTime: View {
    let ms: Int64

    var body: some View {
        TimelineView(.periodic(from: .now, by: 30)) { context in
            Text(Format.relativeTime(ms: ms, now: Format.nowMs(context.date)))
        }
    }
}

/// A small rotating ring; still under Reduce Motion.
struct Spinner: View {
    var size: CGFloat = 14
    var color: Color? = nil
    @Environment(\.palette) private var palette
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let ring = Circle()
            .trim(from: 0.15, to: 1)
            .stroke(color ?? palette.muted, style: StrokeStyle(lineWidth: max(1.5, size / 8), lineCap: .round))
            .frame(width: size, height: size)
        if reduceMotion {
            ring
        } else {
            TimelineView(.animation) { context in
                ring.rotationEffect(.degrees(context.date.timeIntervalSinceReferenceDate.truncatingRemainder(dividingBy: 1.2) / 1.2 * 360))
            }
            .frame(width: size, height: size)
        }
    }
}

/// The connection's state as a dot: green open, amber connecting, red closed.
struct ConnectionDot: View {
    let status: LiveConnection.Status
    @Environment(\.palette) private var palette

    var body: some View {
        Circle()
            .fill(color)
            .frame(width: 8, height: 8)
            .accessibilityLabel(label)
    }

    private var color: Color {
        switch status {
        case .open: palette.done
        case .connecting: palette.approval
        case .closed: palette.failed
        }
    }

    var label: String {
        switch status {
        case .open: "Connected"
        case .connecting: "Connecting"
        case .closed: "Disconnected"
        }
    }
}

/// Centered placeholder: loading, empty or failed.
struct Placeholder<Actions: View>: View {
    var systemImage: String?
    var loading = false
    let message: String
    @ViewBuilder var actions: Actions
    @Environment(\.palette) private var palette

    var body: some View {
        VStack(spacing: 12) {
            if loading {
                ProgressView()
            } else if let systemImage {
                Image(systemName: systemImage).font(.title2).foregroundStyle(palette.dim)
            }
            Text(message)
                .font(.subheadline)
                .foregroundStyle(palette.muted)
                .multilineTextAlignment(.center)
            actions
        }
        .padding(32)
        .frame(maxWidth: .infinity)
    }
}

extension Placeholder where Actions == EmptyView {
    init(systemImage: String? = nil, loading: Bool = false, message: String) {
        self.init(systemImage: systemImage, loading: loading, message: message) { EmptyView() }
    }
}
