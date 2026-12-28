import SopranoKit
import SwiftUI

/// Multi-account usage & rate-limit tracker for Claude, Codex, and Antigravity, with one-tap
/// account switching.
struct UsageView: View {
    @Environment(AppModel.self) private var model
    @Environment(Router.self) private var router
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @State private var refreshing = false

    var body: some View {
        NavigationStack {
            Group {
                if let groups = model.snapshot?.accounts, !groups.isEmpty {
                    List {
                        ForEach(groups) { group in
                            Section {
                                ForEach(group.accounts) { account in
                                    accountCard(group: group, account: account)
                                        .listRowBackground(palette.popover)
                                }
                            } header: {
                                Text(group.providerName).textCase(nil)
                            }
                        }
                    }
                    .listStyle(.insetGrouped)
                    .scrollContentBackground(.hidden)
                    .refreshable { await refreshUsage() }
                } else {
                    Placeholder(
                        systemImage: "chart.bar.xaxis",
                        message: "No Claude, Codex, or Antigravity accounts are configured in Soprano yet."
                    )
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(palette.background.ignoresSafeArea())
            .navigationTitle("Usage")
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button {
                        router.showsSettings = true
                    } label: {
                        Image(systemName: "gearshape")
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        Task { await refreshUsage() }
                    } label: {
                        if refreshing {
                            ProgressView().controlSize(.small)
                        } else {
                            Image(systemName: "arrow.clockwise")
                        }
                    }
                    .disabled(refreshing)
                }
            }
        }
    }

    private func accountCard(group: AccountGroup, account: AccountInfo) -> some View {
        let isActive = group.activeAccountID == account.id
        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(account.email.isEmpty ? "Account" : account.email)
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(palette.foreground)
                            .lineLimit(1)
                        if let plan = account.plan, !plan.isEmpty {
                            Chip(text: plan.capitalized)
                        }
                    }
                    if let problem = account.problem, !problem.isEmpty {
                        Text(problem).font(.caption).foregroundStyle(palette.failed)
                    } else if let notice = account.usageNotice, !notice.isEmpty {
                        Text(notice).font(.caption).foregroundStyle(palette.muted)
                    }
                }
                Spacer(minLength: 4)
                if isActive {
                    Chip(text: "Active", tone: .done)
                } else {
                    Button("Use") {
                        select(provider: group.providerID, accountID: account.id, email: account.email)
                    }
                    .buttonStyle(QuietButtonStyle(compact: true))
                }
            }

            if !account.windows.isEmpty {
                VStack(spacing: 8) {
                    ForEach(account.windows) { window in
                        VStack(alignment: .leading, spacing: 4) {
                            HStack {
                                Text(window.label)
                                    .font(.caption.weight(.medium))
                                    .foregroundStyle(palette.muted)
                                Spacer()
                                if let reset = window.resetsAtMs {
                                    Text(resetText(ms: reset))
                                        .font(.caption2)
                                        .foregroundStyle(palette.dim)
                                }
                                Text("\(window.usedPercent)%")
                                    .font(.caption.weight(.semibold).monospacedDigit())
                                    .foregroundStyle(barColor(window.usedPercent))
                            }
                            GeometryReader { geo in
                                ZStack(alignment: .leading) {
                                    Capsule().fill(palette.raised)
                                    Capsule()
                                        .fill(barColor(window.usedPercent))
                                        .frame(width: geo.size.width * min(1, max(0, CGFloat(window.usedPercent) / 100.0)))
                                }
                            }
                            .frame(height: 6)
                        }
                    }
                }
            }
        }
        .padding(.vertical, 4)
    }

    private func barColor(_ percent: Int) -> Color {
        if percent >= 90 { return palette.failed }
        if percent >= 70 { return palette.approval }
        return palette.done
    }

    private func resetText(ms: Int64) -> String {
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let remaining = ms - nowMs
        if remaining <= 0 { return "resetting" }
        return "resets in \(Format.compactDuration(ms: remaining))"
    }

    private func refreshUsage() async {
        refreshing = true
        do {
            try await model.withService { try await $0.refreshAccounts() }
            try? await Task.sleep(for: .milliseconds(400))
            await model.reloadSnapshot()
        } catch {
            toasts.failed("Could not refresh usage", error)
        }
        refreshing = false
    }

    private func select(provider: String, accountID: String, email: String) {
        Task {
            do {
                try await model.withService { try await $0.selectAccount(provider: provider, accountID: accountID) }
                toasts.show("Switched to \(email)")
                await model.reloadSnapshot()
            } catch {
                toasts.failed("Could not switch account", error)
            }
        }
    }
}
