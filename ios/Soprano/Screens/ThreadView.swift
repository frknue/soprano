import PhotosUI
import SopranoKit
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// One agent's conversation: timeline, pending approval or questions, read aloud bar, composer.
struct ThreadView: View {
    let threadID: String
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(Toasts.self) private var toasts
    @Environment(ReadAloud.self) private var readAloud
    @Environment(\.palette) private var palette
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var timeline = TimelineState()
    @State private var position = ScrollPosition(edge: .bottom)
    /// The newest output is in view and stays there as it grows.
    @State private var follows = true
    @State private var confirmsClose = false
    @State private var editingQueueIndex: Int?
    @State private var editingQueueText = ""
    @State private var showsGitReview = false
    @State private var showsFiles = false
    @State private var showsHandoff = false
    @State private var showsSubagents = false
    @State private var showsTerminal = false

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
        .confirmationDialog("Close this thread?", isPresented: $confirmsClose, titleVisibility: .visible) {
            Button("Close thread", role: .destructive) { closeThread() }
        } message: {
            Text("This closes the agent tab in Soprano on your computer.")
        }
        .sheet(isPresented: Binding(
            get: { editingQueueIndex != nil },
            set: { if !$0 { editingQueueIndex = nil } }
        )) {
            editQueuedSheet
                .environment(\.palette, palette)
                .presentationDetents([.medium])
        }
        .sheet(isPresented: $showsGitReview) {
            if let cwd = model.workingDirectory(for: summary) {
                GitReviewSheet(cwd: cwd, threadID: threadID)
                    .environment(\.palette, palette)
            }
        }
        .sheet(isPresented: $showsFiles) {
            if let cwd = model.workingDirectory(for: summary) {
                FileBrowserSheet(cwd: cwd, title: summary?.project.isEmpty == false ? summary!.project : "Files")
                    .environment(\.palette, palette)
            }
        }
        .sheet(isPresented: $showsHandoff) {
            if let summary {
                HandoffSheet(threadID: threadID, currentProfileID: summary.profileId)
                    .environment(\.palette, palette)
                    .presentationDetents([.medium])
            }
        }
        .sheet(isPresented: $showsSubagents) {
            if let subagents = detail?.subagents, !subagents.isEmpty {
                SubagentsSheet(subagents: subagents)
                    .environment(\.palette, palette)
                    .presentationDetents([.medium, .large])
            }
        }
        .fullScreenCover(isPresented: $showsTerminal) {
            if let cwd = model.workingDirectory(for: summary) {
                TerminalSheet(cwd: cwd, title: summary?.project.isEmpty == false ? summary!.project : "Shell")
                    .environment(\.palette, palette)
            }
        }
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
            ForEach(Array(detail.queuedPrompts.enumerated()), id: \.offset) { index, text in
                UserBubble(
                    text: text,
                    style: .queued,
                    onEdit: {
                        editingQueueIndex = index
                        editingQueueText = text
                    },
                    onRemove: {
                        act(.removeQueued(index: index), "Could not remove queued prompt")
                    }
                )
            }
            ForEach(model.pendingMessages(for: threadID)) { pending in
                UserBubble(
                    text: pending.text,
                    style: .offline,
                    subtitle: pending.lastError ?? "Waiting for connection…",
                    onRemove: { model.removePendingMessage(pending.id) },
                    onRetry: { Task { await model.flushOutbox() } }
                )
            }
        } else if let error = feed?.error {
            if error.isNotFound {
                Placeholder(systemImage: "tray", message: "This thread is no longer open in Soprano.") {
                    Button("Back to agents") {
                        router.path = []
                        router.selectedThreadID = nil
                    }
                    .buttonStyle(QuietButtonStyle())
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
            if readAloud.isActive {
                ReadAloudBar(reader: readAloud)
            }
            if let subagents = detail?.subagents, !subagents.isEmpty {
                let running = subagents.filter { $0.state == "running" }.count
                Button {
                    showsSubagents = true
                } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "person.2.fill").foregroundStyle(running > 0 ? palette.working : palette.muted)
                        Text(running > 0 ? "\(running) running · \(subagents.count) subagents" : "\(subagents.count) subagents")
                            .font(.caption.weight(.medium))
                            .foregroundStyle(palette.foreground)
                        Spacer()
                        Image(systemName: "chevron.right").font(.caption2).foregroundStyle(palette.dim)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .background(palette.popover, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(palette.border))
                }
                .buttonStyle(.plain)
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

    private var editQueuedSheet: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 12) {
                TextField("Queued prompt", text: $editingQueueText, axis: .vertical)
                    .lineLimit(4...10)
                    .fieldStyle()
                Spacer()
            }
            .padding(16)
            .background(palette.background.ignoresSafeArea())
            .navigationTitle("Edit queued prompt")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { editingQueueIndex = nil }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") {
                        if let index = editingQueueIndex {
                            let updated = editingQueueText
                            editingQueueIndex = nil
                            act(.editQueued(index: index, text: updated), "Could not update queued prompt")
                        }
                    }
                }
            }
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
        if let summary {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if model.workingDirectory(for: summary) != nil {
                    Button {
                        showsGitReview = true
                    } label: {
                        Image(systemName: "arrow.triangle.branch")
                    }
                    .accessibilityLabel("Source Control & Diff Review")
                }
                Menu {
                    if model.workingDirectory(for: summary) != nil {
                        Button("Source Control & Diffs", systemImage: "arrow.triangle.branch") {
                            showsGitReview = true
                        }
                        Button("Browse Files", systemImage: "folder") {
                            showsFiles = true
                        }
                        Button("Open Terminal", systemImage: "terminal") {
                            showsTerminal = true
                        }
                        Divider()
                    }
                    if summary.isChat {
                        Button("Hand off to another agent…", systemImage: "arrow.left.arrow.right") {
                            showsHandoff = true
                        }
                    }
                    if summary.canRestart {
                        Button("Restart agent", systemImage: "arrow.clockwise") { act(.restart, "Could not restart") }
                    }
                    if summary.canStop {
                        Button("Stop agent", systemImage: "stop.circle") { act(.stop, "Could not stop") }
                    }
                    Divider()
                    Button("Close thread", systemImage: "xmark.circle", role: .destructive) {
                        if summary.status == "running" {
                            confirmsClose = true
                        } else {
                            closeThread()
                        }
                    }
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

    private func closeThread() {
        Task {
            do {
                try await model.send(.close, to: threadID)
                router.path = []
                if router.selectedThreadID == threadID {
                    router.selectedThreadID = nil
                }
            } catch {
                toasts.failed("Could not close", error)
            }
        }
    }
}

private struct ScrollMetrics: Equatable {
    var content: CGFloat
    var container: CGFloat
    var atBottom: Bool
}

private struct ComposerAttachment: Identifiable {
    let id = UUID()
    let filename: String
    let data: Data
    let thumbnail: UIImage?
}

/// The message field, attachments, `@` file mentions, voice dictation, agent options, Send, and Stop.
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
    @State private var dictation = VoiceDictation()
    @State private var dictationPrefix = ""
    @State private var attachments: [ComposerAttachment] = []
    @State private var showsPhotoPicker = false
    @State private var selectedPhoto: PhotosPickerItem?
    @State private var showsFileImporter = false
    @State private var showsMentionPicker = false
    @State private var mentionSuggestions: [String] = []

    private var cwd: String? {
        model.workingDirectory(for: summary)
    }

    private var activeMentionQuery: String? {
        guard let last = text.split(whereSeparator: \.isWhitespace).last, last.hasPrefix("@") else { return nil }
        return String(last.dropFirst())
    }

    var body: some View {
        let enabled = summary?.acceptsReplies == true
        let turn = detail?.activeTurn
        // Only a chat's turn can be interrupted; a terminal agent's Stop ends its tab (the menu's).
        let stoppable = summary?.isChat == true && turn != nil
        let stopping = turn?.stopping == true || stopRequested
        let hasText = !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !attachments.isEmpty
        VStack(alignment: .leading, spacing: 8) {
            if !mentionSuggestions.isEmpty && activeMentionQuery != nil {
                ScrollView(.horizontal) {
                    HStack(spacing: 6) {
                        ForEach(mentionSuggestions.prefix(8), id: \.self) { path in
                            Button {
                                applyInlineMention(path)
                            } label: {
                                Label((path as NSString).lastPathComponent, systemImage: "doc.text")
                                    .font(.caption.weight(.medium))
                                    .foregroundStyle(palette.foreground)
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 5)
                                    .background(palette.raised, in: Capsule())
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
                .scrollIndicators(.hidden)
            }

            if !attachments.isEmpty {
                ScrollView(.horizontal) {
                    HStack(spacing: 8) {
                        ForEach(attachments) { item in
                            HStack(spacing: 6) {
                                if let thumb = item.thumbnail {
                                    Image(uiImage: thumb)
                                        .resizable()
                                        .scaledToFill()
                                        .frame(width: 24, height: 24)
                                        .clipShape(RoundedRectangle(cornerRadius: 4))
                                } else {
                                    Image(systemName: "doc.fill")
                                        .font(.caption)
                                        .foregroundStyle(palette.accent)
                                }
                                Text(item.filename)
                                    .font(.caption)
                                    .foregroundStyle(palette.foreground)
                                    .lineLimit(1)
                                Button {
                                    attachments.removeAll { $0.id == item.id }
                                } label: {
                                    Image(systemName: "xmark.circle.fill")
                                        .font(.caption)
                                        .foregroundStyle(palette.dim)
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(.horizontal, 8)
                            .padding(.vertical, 5)
                            .background(palette.raised, in: RoundedRectangle(cornerRadius: 8))
                        }
                    }
                }
                .scrollIndicators(.hidden)
            }

            TextField(
                dictation.isRecording ? "Listening…" : enabled ? "Message" : "This agent takes no message right now",
                text: $text, axis: .vertical
            )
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
                Menu {
                    Button("Photo Library", systemImage: "photo") { showsPhotoPicker = true }
                    Button("Attach File", systemImage: "paperclip") { showsFileImporter = true }
                    if cwd != nil {
                        Button("Mention File (@)", systemImage: "at") { showsMentionPicker = true }
                    }
                } label: {
                    Image(systemName: "plus")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(palette.muted)
                        .frame(width: 28, height: 28)
                        .background(palette.raised, in: Circle())
                }
                .disabled(!enabled)
                .accessibilityLabel("Attach or mention")

                if let options = detail?.options, !options.isEmpty {
                    ScrollView(.horizontal) {
                        HStack(spacing: 6) {
                            ForEach(options) { optionMenu($0) }
                        }
                    }
                    .scrollIndicators(.hidden)
                }
                Spacer(minLength: 0)
                Button {
                    toggleDictation()
                } label: {
                    Image(systemName: dictation.isRecording ? "waveform" : "mic")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(dictation.isRecording ? palette.solidForeground : palette.muted)
                        .frame(width: 34, height: 34)
                        .background(dictation.isRecording ? palette.failed : palette.raised, in: Circle())
                }
                .disabled(!enabled)
                .opacity(enabled ? 1 : 0.4)
                .accessibilityLabel(dictation.isRecording ? "Stop dictation" : "Dictate message")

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
        .overlay(
            RoundedRectangle(cornerRadius: 22, style: .continuous)
                .strokeBorder(dictation.isRecording ? palette.failed.opacity(0.6) : palette.border)
        )
        .sensoryFeedback(.impact(weight: .light), trigger: sent)
        .photosPicker(isPresented: $showsPhotoPicker, selection: $selectedPhoto, matching: .images)
        .fileImporter(isPresented: $showsFileImporter, allowedContentTypes: [.item]) { result in
            importFile(result)
        }
        .sheet(isPresented: $showsMentionPicker) {
            if let cwd {
                FileMentionPickerSheet(cwd: cwd) { path in
                    appendMention(path)
                }
                .environment(\.palette, palette)
            }
        }
        .onAppear {
            guard !loaded else { return }
            loaded = true
            text = model.draft(for: threadID)
        }
        .onDisappear { dictation.stop() }
        .onChange(of: text) { _, now in model.setDraft(now, for: threadID) }
        .onChange(of: turn?.id) { _, _ in stopRequested = false }
        .onChange(of: dictation.error) { _, error in
            if let error { toasts.show(error, isError: true) }
        }
        .onChange(of: selectedPhoto) { _, item in
            guard let item else { return }
            selectedPhoto = nil
            Task { await loadPhoto(item) }
        }
        .task(id: activeMentionQuery) {
            guard let q = activeMentionQuery, let cwd else {
                mentionSuggestions = []
                return
            }
            try? await Task.sleep(for: .milliseconds(150))
            guard !Task.isCancelled else { return }
            if let res = try? await model.withService({ try await $0.searchFiles(cwd: cwd, query: q) }) {
                mentionSuggestions = res.matches
            }
        }
    }

    private func loadPhoto(_ item: PhotosPickerItem) async {
        guard let raw = try? await item.loadTransferable(type: Data.self) else {
            toasts.show("Could not load photo.", isError: true)
            return
        }
        let image = UIImage(data: raw)
        let data = image?.jpegData(compressionQuality: 0.82) ?? raw
        let name = "photo-\(Int(Date().timeIntervalSince1970)).jpg"
        attachments.append(ComposerAttachment(filename: name, data: data, thumbnail: image))
    }

    private func importFile(_ result: Result<URL, Error>) {
        guard case .success(let url) = result else { return }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        guard let data = try? Data(contentsOf: url) else {
            toasts.show("Could not read selected file.", isError: true)
            return
        }
        let thumb = UIImage(data: data)
        attachments.append(ComposerAttachment(filename: url.lastPathComponent, data: data, thumbnail: thumb))
    }

    private func appendMention(_ path: String) {
        if text.isEmpty || text.hasSuffix(" ") || text.hasSuffix("\n") {
            text += "@\(path) "
        } else {
            text += " @\(path) "
        }
    }

    private func applyInlineMention(_ path: String) {
        guard let range = text.range(of: "@[^\\s]*$", options: .regularExpression) else {
            appendMention(path)
            return
        }
        text.replaceSubrange(range, with: "@\(path) ")
        mentionSuggestions = []
    }

    private func toggleDictation() {
        if !dictation.isRecording {
            dictationPrefix = text.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        dictation.toggle { spoken in
            text = dictationPrefix.isEmpty ? spoken : "\(dictationPrefix) \(spoken)"
        }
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
        dictation.stop()
        let baseText = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let pendingAttachments = attachments
        guard (!baseText.isEmpty || !pendingAttachments.isEmpty), !sending, summary?.acceptsReplies == true else { return }
        sending = true
        Task {
            do {
                var uploadedPaths: [String] = []
                for item in pendingAttachments {
                    let saved = try await model.withService { try await $0.uploadAttachment(filename: item.filename, data: item.data) }
                    uploadedPaths.append(saved.path.contains(" ") ? "\"\(saved.path)\"" : saved.path)
                }
                let combined: String
                if uploadedPaths.isEmpty {
                    combined = baseText
                } else if baseText.isEmpty {
                    combined = uploadedPaths.joined(separator: " ")
                } else {
                    combined = "\(baseText)\n\(uploadedPaths.joined(separator: " "))"
                }
                let queuedOffline = try await model.sendReplyOrQueue(combined, to: threadID)
                text = ""
                attachments = []
                sent += 1
                if queuedOffline {
                    toasts.show("Offline — queued to send on reconnect")
                }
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
