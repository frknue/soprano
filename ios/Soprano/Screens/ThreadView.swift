import SopranoKit
import SwiftUI

/// One agent's conversation: timeline, pending approval or questions, composer.
struct ThreadView: View {
    let threadID: String
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var timeline = TimelineState()
    @State private var position = ScrollPosition(edge: .bottom)
    /// The newest output is in view and stays there as it grows.
    @State private var follows = true

    private var feed: ThreadFeed? {
        model.feed?.id == threadID ? model.feed : nil
    }

    var body: some View {
        let summary = model.summary(for: threadID)
        let detail = feed?.detail
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 18) {
                content(detail)
            }
            .padding(.horizontal, 16)
            .padding(.top, 12)
            .padding(.bottom, 16)
            .frame(maxWidth: 760)
            .frame(maxWidth: .infinity)
        }
        .scrollPosition($position)
        .defaultScrollAnchor(.bottom, for: .initialOffset)
        .onScrollGeometryChange(for: ScrollMetrics.self) { geometry in
            let bottom = geometry.contentSize.height + geometry.contentInsets.bottom - geometry.containerSize.height
            return ScrollMetrics(
                content: geometry.contentSize.height, container: geometry.containerSize.height,
                atBottom: geometry.contentOffset.y >= bottom - 48)
        } action: { old, new in
            if new.content != old.content || new.container != old.container {
                if follows { position.scrollTo(edge: .bottom) }
            } else {
                follows = new.atBottom
            }
        }
        .scrollDismissesKeyboard(.interactively)
        .background(palette.background.ignoresSafeArea())
        .safeAreaInset(edge: .bottom, spacing: 0) { dock(summary, detail) }
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { toolbar(summary) }
        .toolbarBackground(palette.background, for: .navigationBar)
        .environment(timeline)
        .onAppear { model.open(threadID) }
        .onDisappear { model.close(threadID) }
    }

    @ViewBuilder
    private func content(_ detail: ThreadDetail?) -> some View {
        if let detail {
            if detail.earlierTurns > 0 {
                Button {
                    feed?.showAll()
                } label: {
                    HStack(spacing: 6) {
                        if feed?.isLoadingAll == true { ProgressView().controlSize(.small) }
                        Text("Show \(detail.earlierTurns) earlier \(detail.earlierTurns == 1 ? "turn" : "turns")")
                    }
                }
                .buttonStyle(QuietButtonStyle(ghost: true, compact: true))
                .disabled(feed?.isLoadingAll == true)
                .frame(maxWidth: .infinity)
            }
            if !detail.preamble.isEmpty {
                VStack(alignment: .leading, spacing: 12) {
                    ForEach(detail.preamble) { TurnItemView(scope: "preamble", item: $0) }
                }
            }
            let waiting = detail.pendingApproval != nil
                ? "Waiting for your approval" : detail.pendingInput != nil ? "Waiting for your answers" : nil
            ForEach(detail.turns) { turn in
                TurnView(turn: turn, waiting: turn.id == detail.turns.last?.id ? waiting : nil)
            }
            if detail.turns.isEmpty && detail.preamble.isEmpty {
                Placeholder(
                    loading: detail.loading,
                    message: detail.loading ? "Reading the conversation…" : "Nothing in this conversation yet.")
            }
            ForEach(Array(detail.queuedPrompts.enumerated()), id: \.offset) { _, text in
                UserBubble(text: text, style: .queued)
            }
        } else if let error = feed?.error {
            if error.isNotFound {
                Placeholder(systemImage: "tray", message: "This thread is no longer open in Soprano.") {
                    Button("Back to agents") { router.path = [] }.buttonStyle(QuietButtonStyle())
                }
            } else {
                Placeholder(systemImage: "exclamationmark.triangle", message: error.message) {
                    Button("Try again") { feed?.refresh() }.buttonStyle(QuietButtonStyle())
                }
            }
        } else {
            Placeholder(loading: true, message: "Loading…").padding(.top, 80)
        }
    }

    private func dock(_ summary: ThreadSummary?, _ detail: ThreadDetail?) -> some View {
        VStack(spacing: 10) {
            if !follows {
                HStack {
                    Spacer()
                    Button {
                        follows = true
                        withAnimation(reduceMotion ? nil : .easeOut(duration: 0.25)) {
                            position.scrollTo(edge: .bottom)
                        }
                    } label: {
                        Image(systemName: "arrow.down")
                            .font(.body.weight(.semibold))
                            .foregroundStyle(palette.foreground)
                            .frame(width: 40, height: 40)
                            .background(palette.popover, in: Circle())
                            .overlay(Circle().strokeBorder(palette.border))
                            .shadow(color: .black.opacity(0.15), radius: 6, y: 2)
                    }
                    .accessibilityLabel("Scroll to the latest message")
                }
            }
            if let approval = detail?.pendingApproval {
                ApprovalCard(threadID: threadID, approval: approval).id(approval)
            }
            if let input = detail?.pendingInput {
                QuestionCard(threadID: threadID, request: input).id(input)
            }
            Composer(threadID: threadID, summary: summary, detail: detail) {
                follows = true
                position.scrollTo(edge: .bottom)
            }
        }
        .frame(maxWidth: 760)
        .padding(.horizontal, 12)
        .padding(.top, 6)
        .padding(.bottom, 8)
        .frame(maxWidth: .infinity)
        .background {
            LinearGradient(
                stops: [.init(color: palette.background.opacity(0), location: 0), .init(color: palette.background, location: 0.35)],
                startPoint: .top, endPoint: .bottom
            )
            .ignoresSafeArea()
        }
    }

    @ToolbarContentBuilder
    private func toolbar(_ summary: ThreadSummary?) -> some ToolbarContent {
        ToolbarItem(placement: .principal) {
            VStack(spacing: 2) {
                Text(summary?.title.isEmpty == false ? summary!.title : "Thread")
                    .font(.headline)
                    .foregroundStyle(palette.foreground)
                    .lineLimit(1)
                if let summary {
                    HStack(spacing: 6) {
                        Text(summary.project).foregroundStyle(palette.muted)
                        Text(summary.profileName)
                            .foregroundStyle(palette.muted)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1)
                            .background(palette.raised, in: Capsule())
                        if let pill = summary.pill { StatusPill(pill: pill) }
                    }
                    .font(.caption)
                    .lineLimit(1)
                }
            }
            .accessibilityElement(children: .combine)
        }
        if let summary, summary.canStop || summary.canRestart {
            ToolbarItem(placement: .topBarTrailing) {
                Menu {
                    Button("Restart agent", systemImage: "arrow.clockwise") { act(.restart, "Could not restart") }
                        .disabled(!summary.canRestart)
                    Button("Stop agent", systemImage: "stop.circle", role: .destructive) { act(.stop, "Could not stop") }
                        .disabled(!summary.canStop)
                } label: {
                    Image(systemName: "ellipsis.circle")
                }
                .accessibilityLabel("Thread actions")
            }
        }
    }

    private func act(_ action: ThreadAction, _ failure: String) {
        Task {
            do {
                try await model.send(action, to: threadID)
            } catch {
                toasts.failed(failure, error)
            }
        }
    }
}

private struct ScrollMetrics: Equatable {
    var content: CGFloat
    var container: CGFloat
    var atBottom: Bool
}

/// The message field, the agent's options, Send, and Stop while a chat's turn runs.
struct Composer: View {
    let threadID: String
    let summary: ThreadSummary?
    let detail: ThreadDetail?
    let onSent: () -> Void
    @Environment(AppModel.self) private var model
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @State private var text = ""
    @State private var loaded = false
    @State private var sending = false
    @State private var stopRequested = false
    @State private var sent = 0

    var body: some View {
        let enabled = summary?.acceptsReplies == true
        let turn = detail?.activeTurn
        // Only a chat's turn can be interrupted; a terminal agent's Stop ends its tab (the menu's).
        let stoppable = summary?.isChat == true && turn != nil
        let stopping = turn?.stopping == true || stopRequested
        let hasText = !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        VStack(alignment: .leading, spacing: 8) {
            TextField(enabled ? "Message" : "This agent takes no message right now", text: $text, axis: .vertical)
                .lineLimit(1...6)
                .disabled(!enabled)
                .foregroundStyle(palette.foreground)
                .onKeyPress(keys: [.return], phases: .down) { press in
                    // Hardware keyboards: ⌘↩ sends; plain Return makes a new line.
                    guard press.modifiers.contains(.command) else { return .ignored }
                    submit()
                    return .handled
                }
            HStack(spacing: 8) {
                if let options = detail?.options, !options.isEmpty {
                    ScrollView(.horizontal) {
                        HStack(spacing: 6) {
                            ForEach(options) { optionMenu($0) }
                        }
                    }
                    .scrollIndicators(.hidden)
                }
                Spacer(minLength: 0)
                if stoppable && !hasText {
                    Button {
                        stop()
                    } label: {
                        Image(systemName: "stop.fill")
                            .font(.footnote)
                            .foregroundStyle(palette.solidForeground)
                            .frame(width: 34, height: 34)
                            .background(palette.solid, in: Circle())
                    }
                    .disabled(stopping)
                    .opacity(stopping ? 0.5 : 1)
                    .accessibilityLabel(stopping ? "Stopping" : "Stop")
                } else {
                    Button {
                        submit()
                    } label: {
                        Group {
                            if sending {
                                ProgressView().controlSize(.small).tint(palette.solidForeground)
                            } else {
                                Image(systemName: "arrow.up").font(.body.weight(.semibold))
                            }
                        }
                        .foregroundStyle(palette.solidForeground)
                        .frame(width: 34, height: 34)
                        .background(palette.solid, in: Circle())
                    }
                    .disabled(!enabled || !hasText || sending)
                    .opacity(!enabled || !hasText ? 0.4 : 1)
                    .accessibilityLabel("Send")
                }
            }
        }
        .padding(.horizontal, 14)
        .padding(.top, 12)
        .padding(.bottom, 8)
        .background(palette.popover, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 22, style: .continuous).strokeBorder(palette.border))
        .sensoryFeedback(.impact(weight: .light), trigger: sent)
        .onAppear {
            guard !loaded else { return }
            loaded = true
            text = model.draft(for: threadID)
        }
        .onChange(of: text) { _, now in model.setDraft(now, for: threadID) }
        .onChange(of: turn?.id) { _, _ in stopRequested = false }
    }

    private func optionMenu(_ option: ConfigOption) -> some View {
        Menu {
            Picker(option.name, selection: Binding(
                get: { option.currentValue },
                set: { value in setOption(option, value) }
            )) {
                ForEach(option.values, id: \.value) { Text($0.name).tag($0.value) }
            }
        } label: {
            HStack(spacing: 4) {
                Text(option.currentName).lineLimit(1)
                Image(systemName: "chevron.down").font(.caption2.weight(.semibold))
            }
            .font(.caption.weight(.medium))
            .foregroundStyle(palette.muted)
            .padding(.horizontal, 10)
            .frame(height: 28)
            .background(palette.raised, in: Capsule())
        }
        .accessibilityLabel(option.name)
    }

    private func setOption(_ option: ConfigOption, _ value: String) {
        guard value != option.currentValue else { return }
        Task {
            do {
                try await model.send(.setOption(id: option.id, value: value), to: threadID)
            } catch {
                toasts.failed(option.name, error)
            }
        }
    }

    private func submit() {
        let message = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !message.isEmpty, !sending, summary?.acceptsReplies == true else { return }
        sending = true
        Task {
            do {
                try await model.send(.reply(message), to: threadID)
                text = ""
                sent += 1
                onSent()
            } catch {
                toasts.failed("Could not send", error)
            }
            sending = false
        }
    }

    private func stop() {
        stopRequested = true
        Task {
            do {
                try await model.send(.cancel, to: threadID)
            } catch {
                stopRequested = false
                toasts.failed("Could not stop", error)
            }
        }
    }
}
