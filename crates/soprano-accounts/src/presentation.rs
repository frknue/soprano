//! Plain presentation data for the status bar's usage segment and the usage card popover.

use crate::controller::{AccountsController, SnapshotObserver};
use crate::models::{
    AccountProvider, AccountRow, AccountsSnapshot, Timestamp, UsageSeverity, UsageWindow, seconds_between,
    usage_format,
};

/// What the status bar and usage popover read and trigger refreshes through:
/// `AccountsController` in the app, a fake in tests.
pub trait AccountsSource {
    fn snapshot(&self) -> AccountsSnapshot;
    fn add_observer(&self, id: &str, handler: SnapshotObserver);
    fn remove_observer(&self, id: &str);
    fn refresh(&self, force: bool);
}

impl AccountsSource for AccountsController {
    fn snapshot(&self) -> AccountsSnapshot {
        AccountsController::snapshot(self)
    }
    fn add_observer(&self, id: &str, handler: SnapshotObserver) {
        AccountsController::add_observer(self, id, handler);
    }
    fn remove_observer(&self, id: &str) {
        AccountsController::remove_observer(self, id);
    }
    fn refresh(&self, force: bool) {
        AccountsController::refresh(self, force);
    }
}

/// "Updated 4m ago": recomputed on every rebuild.
pub fn refresh_text(snapshot: &AccountsSnapshot, now: &Timestamp) -> String {
    if snapshot.is_refreshing {
        return "Updating…".into();
    }
    let Some(last) = snapshot.last_refresh else { return "Not updated yet".into() };
    let seconds = seconds_between(&last, now).max(0.0);
    if seconds < 60.0 {
        return "Updated just now".into();
    }
    let minutes = (seconds / 60.0) as i64;
    if minutes < 60 {
        return format!("Updated {minutes}m ago");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return format!("Updated {hours}h ago");
    }
    format!("Updated {}d ago", hours / 24)
}

// MARK: - Status bar

/// One provider in the status bar: "Claude 18% · 3h 5m".
#[derive(Debug, Clone, PartialEq)]
pub struct StatusUsageSegment {
    pub provider: AccountProvider,
    /// "Claude"
    pub name: &'static str,
    pub fraction: f64,
    /// "18%"
    pub percent: String,
    pub severity: UsageSeverity,
    /// "3h 5m", when the window's reset is known and ahead.
    pub reset: Option<String>,
}

impl StatusUsageSegment {
    /// "Claude 18% · 3h 5m"
    pub fn text(&self) -> String {
        match &self.reset {
            Some(reset) => format!("{} {} · {reset}", self.name, self.percent),
            None => format!("{} {}", self.name, self.percent),
        }
    }
}

/// Separates providers in the status bar (drawn in the border color).
pub const STATUS_USAGE_SEPARATOR: &str = "  |  ";

/// Each provider's tightest window of its default account (`AccountsSnapshot::headline`);
/// empty when no provider has usage yet, and the usage segment is hidden.
pub fn status_usage(snapshot: &AccountsSnapshot, now: &Timestamp) -> Vec<StatusUsageSegment> {
    AccountProvider::ALL
        .into_iter()
        .filter_map(|provider| {
            let (_, usage) = snapshot.headline(provider)?;
            let window = usage.tightest()?;
            Some(StatusUsageSegment {
                provider,
                name: provider.display_name(),
                fraction: window.used_fraction,
                percent: usage_format::percent(window.used_fraction),
                severity: UsageSeverity::of(window.used_fraction),
                reset: usage_format::time_until(window.resets_at.as_ref(), now),
            })
        })
        .collect()
}

/// `Claude 9% · 4h 12m  |  Codex 75% · 5d 8h`; None when no provider has usage yet.
pub fn status_usage_text(snapshot: &AccountsSnapshot, now: &Timestamp) -> Option<String> {
    let segments = status_usage(snapshot, now);
    (!segments.is_empty()).then(|| {
        segments.iter().map(StatusUsageSegment::text).collect::<Vec<_>>().join(STATUS_USAGE_SEPARATOR)
    })
}

/// The status bar's tooltip on the usage segment.
pub const STATUS_USAGE_TOOLTIP: &str = "Usage — click for details";

// MARK: - Usage card

/// The status bar's usage popover: per signed-in provider, its default login
/// and one bar per usage window, plus a Refresh control.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageCard {
    pub providers: Vec<UsageCardProvider>,
    /// Shown when no tool has a signed-in default login.
    pub empty_text: Option<&'static str>,
    pub updated: String,
    pub refresh_title: &'static str,
    pub refresh_enabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageCardProvider {
    pub provider: AccountProvider,
    pub row: UsageCardRow,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageCardRow {
    pub name: String,
    pub has_problem: bool,
    pub tooltip: String,
    /// Empty: show "no usage data".
    pub windows: Vec<UsageCardLine>,
}

pub const USAGE_CARD_NO_USAGE: &str = "no usage data";

/// One window: its label, a bar filled to `fraction`, the percentage in the
/// severity color, and the time until it resets.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageCardLine {
    pub label: String,
    pub fraction: f64,
    pub percent: String,
    pub severity: UsageSeverity,
    pub reset: Option<String>,
}

impl UsageCard {
    pub fn build(snapshot: &AccountsSnapshot, now: &Timestamp) -> Self {
        let mut providers: Vec<UsageCardProvider> = Vec::new();
        for provider in AccountProvider::ALL {
            let Some(row) = snapshot.accounts.get(&provider) else { continue };
            providers.push(UsageCardProvider { provider, row: card_row(row, now) });
        }
        Self {
            empty_text: providers.is_empty().then_some("No signed-in accounts."),
            providers,
            updated: refresh_text(snapshot, now),
            refresh_title: if snapshot.is_refreshing { "Refreshing…" } else { "Refresh" },
            refresh_enabled: !snapshot.is_refreshing,
        }
    }
}

fn card_row(row: &AccountRow, now: &Timestamp) -> UsageCardRow {
    let problem = row.problem.clone().filter(|problem| !problem.is_empty());
    let email = &row.identity.email;
    let tooltip = match (&problem, &row.organization_name) {
        (Some(problem), _) => problem.clone(),
        (None, Some(organization)) => format!("{email} · {organization}"),
        (None, None) => email.clone(),
    };
    UsageCardRow {
        name: if email.is_empty() { row.problem.clone().unwrap_or_default() } else { email.clone() },
        has_problem: problem.is_some(),
        tooltip,
        windows: row
            .usage
            .as_ref()
            .map(|usage| usage.windows.iter().map(|window| card_line(window, now)).collect())
            .unwrap_or_default(),
    }
}

fn card_line(window: &UsageWindow, now: &Timestamp) -> UsageCardLine {
    UsageCardLine {
        label: window.label.clone(),
        fraction: window.used_fraction,
        percent: usage_format::percent(window.used_fraction),
        severity: UsageSeverity::of(window.used_fraction),
        reset: usage_format::time_until(window.resets_at.as_ref(), now),
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::models::{AccountIdentity, AccountUsage, timestamp_from_seconds};

    #[test]
    fn status_usage_formats_each_provider_with_usage() {
        let now = timestamp_from_seconds(1_000.0).unwrap();
        let mut snapshot = AccountsSnapshot::default();
        snapshot.accounts.insert(
            AccountProvider::Claude,
            AccountRow {
                identity: AccountIdentity::new("ada@example.com", None),
                usage: Some(AccountUsage {
                    windows: vec![
                        UsageWindow {
                            label: "5h".into(),
                            used_fraction: 0.09,
                            resets_at: Some(now + Duration::minutes(252)),
                        },
                        UsageWindow { label: "7d".into(), used_fraction: 0.06, resets_at: None },
                    ],
                    fetched_at: now,
                }),
                ..AccountRow::default()
            },
        );
        snapshot.accounts.insert(
            AccountProvider::Codex,
            AccountRow {
                identity: AccountIdentity::new("eric@example.com", None),
                usage: Some(AccountUsage {
                    windows: vec![UsageWindow {
                        label: "7d".into(),
                        used_fraction: 0.75,
                        resets_at: Some(now + Duration::hours(128)),
                    }],
                    fetched_at: now,
                }),
                ..AccountRow::default()
            },
        );

        assert_eq!(
            status_usage_text(&snapshot, &now).as_deref(),
            Some("Claude 9% · 4h 12m  |  Codex 75% · 5d 8h")
        );
    }

    #[test]
    fn usage_card_shows_empty_text_when_no_provider_is_signed_in() {
        let now = timestamp_from_seconds(1_000.0).unwrap();
        let card = UsageCard::build(&AccountsSnapshot::default(), &now);
        assert!(card.providers.is_empty());
        assert_eq!(card.empty_text, Some("No signed-in accounts."));
        assert_eq!(card.refresh_title, "Refresh");
        assert!(card.refresh_enabled);
    }

    #[test]
    fn usage_card_lists_signed_in_providers_in_fixed_order() {
        let now = timestamp_from_seconds(1_000.0).unwrap();
        let mut snapshot =
            AccountsSnapshot { last_refresh: Some(now - Duration::minutes(3)), ..Default::default() };
        snapshot.accounts.insert(
            AccountProvider::Codex,
            AccountRow { identity: AccountIdentity::new("eric@example.com", None), ..AccountRow::default() },
        );
        snapshot.accounts.insert(
            AccountProvider::Claude,
            AccountRow {
                identity: AccountIdentity::new("ada@example.com", None),
                organization_name: Some("Acme".into()),
                ..AccountRow::default()
            },
        );

        let card = UsageCard::build(&snapshot, &now);
        assert_eq!(card.empty_text, None);
        assert_eq!(card.providers.len(), 2);
        assert_eq!(card.providers[0].provider, AccountProvider::Claude);
        assert_eq!(card.providers[0].row.tooltip, "ada@example.com · Acme");
        assert_eq!(card.providers[1].provider, AccountProvider::Codex);
        assert_eq!(card.updated, "Updated 3m ago");
    }
}
