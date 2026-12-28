import SopranoKit
import SwiftUI

/// Scheduled automations and their recent run outcomes, with remote enable/disable toggles.
struct AutomationsView: View {
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @State private var expanded: Set<String> = []

    var body: some View {
        NavigationStack {
            Group {
                if let automations = model.snapshot?.automations, !automations.isEmpty {
                    List {
                        ForEach(automations) { item in
                            row(item)
                                .listRowBackground(palette.popover)
                        }
                    }
                    .listStyle(.insetGrouped)
                    .scrollContentBackground(.hidden)
                    .refreshable { await model.reloadSnapshot() }
                } else {
                    Placeholder(
                        systemImage: "clock.badge.checkmark",
                        message: "No scheduled automations are set up in Soprano yet."
                    )
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(palette.background.ignoresSafeArea())
            .navigationTitle("Automations")
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button {
                        router.showsSettings = true
                    } label: {
                        Image(systemName: "gearshape")
                    }
                }
            }
        }
    }

    private func row(_ item: AutomationItem) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(item.name.isEmpty ? item.id : item.name)
                        .font(.body.weight(.semibold))
                        .foregroundStyle(palette.foreground)
                    Text("\(item.schedule) · \(item.project) · \(item.agentID)")
                        .font(.caption)
                        .foregroundStyle(palette.muted)
                        .lineLimit(1)
                }
                Spacer()
                Toggle("", isOn: Binding(
                    get: { item.enabled },
                    set: { enabled in toggle(item, enabled: enabled) }
                ))
                .labelsHidden()
            }

            if item.lastStatus != nil || item.runCount > 0 {
                HStack(spacing: 8) {
                    if let status = item.lastStatus {
                        Chip(text: status, tone: statusTone(status))
                    }
                    if let ms = item.lastRunMs {
                        RelativeTime(ms: ms).font(.caption).foregroundStyle(palette.dim)
                    }
                    Spacer()
                    Text("\(item.runCount) \(item.runCount == 1 ? "run" : "runs")")
                        .font(.caption)
                        .foregroundStyle(palette.dim)
                }
            }

            if let output = item.lastOutput, !output.isEmpty {
                let isOpen = expanded.contains(item.id)
                Button {
                    if isOpen { expanded.remove(item.id) } else { expanded.insert(item.id) }
                } label: {
                    Label(isOpen ? "Hide last output" : "Show last output", systemImage: isOpen ? "chevron.down" : "chevron.right")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(palette.accent)
                }
                .buttonStyle(.plain)

                if isOpen {
                    Text(output)
                        .font(.caption)
                        .foregroundStyle(palette.muted)
                        .textSelection(.enabled)
                        .padding(8)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(palette.canvas, in: RoundedRectangle(cornerRadius: 8))
                }
            }
        }
        .padding(.vertical, 4)
    }

    private func statusTone(_ status: String) -> PillTone {
        let lower = status.lowercased()
        if lower.contains("run") { return .working }
        if lower.contains("fail") || lower.contains("err") { return .failed }
        if lower.contains("wait") { return .approval }
        return .done
    }

    private func toggle(_ item: AutomationItem, enabled: Bool) {
        Task {
            do {
                try await model.withService { try await $0.toggleAutomation(id: item.id, enabled: enabled) }
                await model.reloadSnapshot()
            } catch {
                toasts.failed("Could not update automation", error)
            }
        }
    }
}
