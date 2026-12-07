import SopranoKit
import SwiftUI

/// The approval the agent waits for, with the answers it offers; allowing once is primary.
struct ApprovalCard: View {
    let threadID: String
    let approval: Approval
    @Environment(AppModel.self) private var model
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @State private var sending: String?
    @State private var answered = 0

    var body: some View {
        CardFrame(icon: "exclamationmark.shield", tint: palette.approval) {
            Text(approval.title).font(.headline)
        } content: {
            if let reason = approval.reason, !reason.isEmpty {
                Text(reason).font(.subheadline).foregroundStyle(palette.muted)
            }
            if approval.isCommand {
                Text(approval.detail)
                    .font(.mono)
                    .lineLimit(12)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(10)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(palette.canvas, in: RoundedRectangle(cornerRadius: 8))
            } else {
                Text(approval.detail).font(.subheadline).textSelection(.enabled)
            }
            // Two answers share a row; more get a row each, so no label is cut.
            if approval.options.count <= 2 {
                HStack(spacing: 8) { buttons }
            } else {
                VStack(spacing: 8) { buttons }
            }
        }
        .sensoryFeedback(.success, trigger: answered)
    }

    @ViewBuilder
    private var buttons: some View {
        let primary = approval.primaryOption
        ForEach(approval.options) { option in
            Button {
                answer(option)
            } label: {
                HStack(spacing: 6) {
                    if sending == option.id { ProgressView().controlSize(.small) }
                    Text(option.label).lineLimit(1)
                }
                .frame(maxWidth: .infinity)
            }
            .disabled(sending != nil)
            .modifier(OptionButtonStyle(primary: option == primary, ghost: !option.allows))
        }
    }

    private func answer(_ option: Approval.Option) {
        sending = option.id
        Task {
            do {
                try await model.send(.approve(optionID: option.id), to: threadID)
                answered += 1
            } catch {
                toasts.failed("Could not answer", error)
            }
            sending = nil
        }
    }
}

private struct OptionButtonStyle: ViewModifier {
    let primary: Bool
    let ghost: Bool

    func body(content: Content) -> some View {
        if primary {
            content.buttonStyle(SolidButtonStyle())
        } else {
            content.buttonStyle(QuietButtonStyle(ghost: ghost))
        }
    }
}

/// The agent's questions, one at a time: options, a typed answer where allowed, Next or Submit,
/// Back, Dismiss.
struct QuestionCard: View {
    let threadID: String
    let request: UserInput
    @Environment(AppModel.self) private var model
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @State private var index = 0
    @State private var selected: [String: [String]] = [:]
    @State private var typed: [String: String] = [:]
    @State private var busy = false
    @State private var answered = 0

    var body: some View {
        let questions = request.questions
        if !questions.isEmpty {
            let current = min(index, questions.count - 1)
            let question = questions[current]
            let last = current == questions.count - 1
            CardFrame(icon: "questionmark.bubble", tint: palette.input) {
                HStack {
                    if question.header.isEmpty {
                        Text("Question").font(.headline)
                    } else {
                        Text(question.header)
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(palette.accent)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(palette.accent.opacity(0.14), in: Capsule())
                    }
                    Spacer()
                    if questions.count > 1 {
                        Text("\(current + 1)/\(questions.count)").font(.caption).foregroundStyle(palette.dim).monospacedDigit()
                    }
                }
            } content: {
                Text(question.prompt).font(.body)
                if !question.options.isEmpty {
                    VStack(spacing: 6) {
                        ForEach(question.options, id: \.label) { option in
                            optionRow(question, option)
                        }
                    }
                }
                if question.takesText {
                    TextField(
                        question.options.isEmpty
                            ? "Type your answer…" : question.allowsMultiple ? "Something else…" : "Or type an answer…",
                        text: textBinding(question), axis: .vertical
                    )
                    .lineLimit(1...4)
                    .fieldStyle()
                }
                HStack(spacing: 8) {
                    Button("Dismiss") { dismiss() }
                        .buttonStyle(QuietButtonStyle(ghost: true, compact: true))
                    Spacer()
                    if current > 0 {
                        Button("Back") { index = current - 1 }
                            .buttonStyle(QuietButtonStyle(ghost: true, compact: true))
                    }
                    Button {
                        if last { submit() } else { index = current + 1 }
                    } label: {
                        HStack(spacing: 6) {
                            if busy && last { ProgressView().controlSize(.small) }
                            Text(last ? "Submit" : "Next")
                        }
                    }
                    .buttonStyle(SolidButtonStyle())
                    .disabled(answer(question) == nil)
                }
                .disabled(busy)
            }
            .sensoryFeedback(.success, trigger: answered)
        }
    }

    private func optionRow(_ question: UserQuestion, _ option: UserQuestion.Option) -> some View {
        let isOn = selected[question.id, default: []].contains(option.label)
        return Button {
            var values = selected[question.id, default: []]
            if question.allowsMultiple {
                if isOn { values.removeAll { $0 == option.label } } else { values.append(option.label) }
            } else {
                values = isOn ? [] : [option.label]
                // A picked option replaces typed text for a single-choice question.
                typed[question.id] = ""
            }
            selected[question.id] = values
        } label: {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Image(systemName: question.allowsMultiple
                    ? (isOn ? "checkmark.square.fill" : "square")
                    : (isOn ? "largecircle.fill.circle" : "circle"))
                    .foregroundStyle(isOn ? palette.accent : palette.dim)
                VStack(alignment: .leading, spacing: 2) {
                    Text(option.label).foregroundStyle(palette.foreground)
                    if let description = option.description, !description.isEmpty {
                        Text(description).font(.footnote).foregroundStyle(palette.muted)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(10)
            .background(isOn ? palette.accent.opacity(0.1) : palette.raised, in: RoundedRectangle(cornerRadius: 10))
            .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(isOn ? palette.accent.opacity(0.5) : palette.border))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(isOn ? .isSelected : [])
    }

    private func textBinding(_ question: UserQuestion) -> Binding<String> {
        Binding {
            typed[question.id, default: ""]
        } set: { text in
            typed[question.id] = text
            // Typed text replaces the selection of a single-choice question.
            if !question.allowsMultiple && !text.trimmingCharacters(in: .whitespaces).isEmpty {
                selected[question.id] = []
            }
        }
    }

    /// The answer values for one question, or nil when it is not answerable yet.
    private func answer(_ question: UserQuestion) -> [String]? {
        let picked = selected[question.id, default: []]
        let text = question.takesText ? typed[question.id, default: ""].trimmingCharacters(in: .whitespacesAndNewlines) : ""
        if question.allowsMultiple {
            let values = text.isEmpty ? picked : picked + [text]
            return values.isEmpty ? nil : values
        }
        if !text.isEmpty { return [text] }
        return picked.isEmpty ? nil : picked
    }

    private func submit() {
        var answers: [String: [String]] = [:]
        for question in request.questions { answers[question.id] = answer(question) ?? [] }
        busy = true
        Task {
            do {
                try await model.send(.answer(answers), to: threadID)
                answered += 1
            } catch {
                toasts.failed("Could not send the answers", error)
            }
            busy = false
        }
    }

    private func dismiss() {
        busy = true
        Task {
            do {
                try await model.send(.declineInput, to: threadID)
            } catch {
                toasts.failed("Could not dismiss", error)
            }
            busy = false
        }
    }
}

/// A pending card's frame: a tinted icon, a header, the body.
struct CardFrame<Header: View, Content: View>: View {
    let icon: String
    let tint: Color
    @ViewBuilder let header: Header
    @ViewBuilder let content: Content
    @Environment(\.palette) private var palette

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: icon).foregroundStyle(tint)
                header
            }
            content
        }
        .foregroundStyle(palette.foreground)
        .padding(14)
        .background(palette.popover, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(tint.opacity(0.35)))
    }
}
