//! The single-account usage snapshot the status bar and usage popover render.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// A point in time. Every date in this crate is UTC.
pub type Timestamp = DateTime<Utc>;

/// `seconds` since 1970 as a timestamp; None for values chrono cannot represent.
pub fn timestamp_from_seconds(seconds: f64) -> Option<Timestamp> {
    if !seconds.is_finite() {
        return None;
    }
    let whole = seconds.floor();
    let nanos = ((seconds - whole) * 1_000_000_000.0).round().clamp(0.0, 999_999_999.0) as u32;
    DateTime::from_timestamp(whole as i64, nanos)
}

/// Seconds since 1970, with fractions.
pub fn seconds_since_epoch(date: &Timestamp) -> f64 {
    date.timestamp() as f64 + f64::from(date.timestamp_subsec_nanos()) / 1_000_000_000.0
}

/// Seconds from `earlier` to `later` (negative when `later` is earlier).
pub(crate) fn seconds_between(earlier: &Timestamp, later: &Timestamp) -> f64 {
    seconds_since_epoch(later) - seconds_since_epoch(earlier)
}

/// A subscription provider whose default login usage Soprano reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccountProvider {
    Claude,
    Codex,
    Antigravity,
}

impl AccountProvider {
    pub const ALL: [AccountProvider; 3] =
        [AccountProvider::Claude, AccountProvider::Codex, AccountProvider::Antigravity];

    pub fn raw_value(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }
}

/// Who a login belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AccountIdentity {
    pub email: String,
    /// Claude: the organization UUID. Codex: the ChatGPT account (workspace) id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<String>,
}

impl AccountIdentity {
    pub fn new(email: impl Into<String>, organization_id: Option<String>) -> Self {
        Self { email: email.into(), organization_id }
    }

    /// Emails compare case-insensitively; the organization exactly.
    pub fn key(&self) -> String {
        format!("{}|{}", self.email.to_lowercase(), self.organization_id.as_deref().unwrap_or(""))
    }
}

/// One rate-limit window, such as the 5-hour or the weekly limit.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageWindow {
    /// Short label: "5h", "7d", "7d opus".
    pub label: String,
    /// Share of the window used: 0…1, above 1 when a plan allows overage.
    pub used_fraction: f64,
    pub resets_at: Option<Timestamp>,
}

/// The provider's rate-limit report for one account.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountUsage {
    pub windows: Vec<UsageWindow>,
    pub fetched_at: Timestamp,
}

impl AccountUsage {
    /// The window closest to its limit: the one that stops work first. On a
    /// tie the earlier window wins.
    pub fn tightest(&self) -> Option<&UsageWindow> {
        let mut best: Option<&UsageWindow> = None;
        for window in &self.windows {
            if best.is_none_or(|current| current.used_fraction < window.used_fraction) {
                best = Some(window);
            }
        }
        best
    }
}

/// A signed-in default account for one provider.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AccountRow {
    pub identity: AccountIdentity,
    pub organization_name: Option<String>,
    /// The subscription tier as the provider names it ("max", "pro", "team").
    pub plan: Option<String>,
    pub usage: Option<AccountUsage>,
    /// Something the user has to act on, such as an unreadable credential store.
    pub problem: Option<String>,
}

/// Everything the status bar and usage popover render.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AccountsSnapshot {
    pub accounts: BTreeMap<AccountProvider, AccountRow>,
    pub is_refreshing: bool,
    pub last_refresh: Option<Timestamp>,
}

impl AccountsSnapshot {
    /// The default account and its usage for `provider`, when signed in and usage is known.
    pub fn headline(&self, provider: AccountProvider) -> Option<(&AccountRow, &AccountUsage)> {
        let row = self.accounts.get(&provider)?;
        Some((row, row.usage.as_ref()?))
    }
}

/// Text for usage figures, shared by the status bar and usage popover.
pub mod usage_format {
    use super::{AccountUsage, Timestamp, UsageWindow, seconds_between};

    /// "9%"
    pub fn percent(fraction: f64) -> String {
        format!("{}%", (fraction.max(0.0) * 100.0).round() as i64)
    }

    /// Time until `date`: "47m", "3h 54m", "5d 17h". None when unknown or past.
    pub fn time_until(date: Option<&Timestamp>, now: &Timestamp) -> Option<String> {
        let seconds = seconds_between(now, date?);
        if seconds <= 0.0 {
            return None;
        }
        let minutes = (seconds / 60.0).ceil() as i64;
        if minutes < 60 {
            return Some(format!("{minutes}m"));
        }
        let hours = minutes / 60;
        if hours < 24 {
            return Some(format!("{hours}h {}m", minutes % 60));
        }
        Some(format!("{}d {}h", hours / 24, hours % 24))
    }

    /// One window: "5h 9%", with the reset when known: "5h 9% · 3h 54m".
    pub fn window(window: &UsageWindow, now: &Timestamp) -> String {
        let base = format!("{} {}", window.label, percent(window.used_fraction));
        match time_until(window.resets_at.as_ref(), now) {
            Some(reset) => format!("{base} · {reset}"),
            None => base,
        }
    }

    /// Every window of a report: "5h 9% · 7d 10%".
    pub fn summary(usage: &AccountUsage) -> String {
        usage
            .windows
            .iter()
            .map(|window| format!("{} {}", window.label, percent(window.used_fraction)))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// How close a usage figure is to its limit: warning from 70 %, danger from
/// 90 %.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UsageSeverity {
    /// Room left: ink (status bar) or muted (card).
    Normal,
    /// From 70 %.
    Warning,
    /// From 90 %.
    Danger,
}

impl UsageSeverity {
    pub fn of(fraction: f64) -> Self {
        if fraction >= 0.9 {
            Self::Danger
        } else if fraction >= 0.7 {
            Self::Warning
        } else {
            Self::Normal
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: f64) -> Timestamp {
        timestamp_from_seconds(seconds).unwrap()
    }

    #[test]
    fn reset_countdowns_round_up_to_the_minute_and_switch_units_at_hours_and_days() {
        let now = at(0.0);
        let until = |seconds: f64| usage_format::time_until(Some(&at(seconds)), &now);
        assert_eq!(until(1.0).as_deref(), Some("1m"));
        assert_eq!(until(59.0 * 60.0).as_deref(), Some("59m"));
        assert_eq!(until(60.0 * 60.0).as_deref(), Some("1h 0m"));
        assert_eq!(until(3.0 * 3600.0 + 54.0 * 60.0).as_deref(), Some("3h 54m"));
        assert_eq!(until(24.0 * 3600.0).as_deref(), Some("1d 0h"));
        assert_eq!(until(5.0 * 86_400.0 + 17.0 * 3600.0).as_deref(), Some("5d 17h"));
        assert_eq!(until(-5.0), None);
        assert_eq!(usage_format::time_until(None, &now), None);
    }

    #[test]
    fn usage_figures_read_as_rounded_percentages_and_window_summaries() {
        let now = at(0.0);
        let window = UsageWindow { label: "5h".into(), used_fraction: 0.094, resets_at: Some(at(14_040.0)) };
        assert_eq!(usage_format::percent(-0.2), "0%");
        assert_eq!(usage_format::percent(1.234), "123%");
        assert_eq!(usage_format::window(&window, &now), "5h 9% · 3h 54m");
        let usage = AccountUsage {
            windows: vec![window, UsageWindow { label: "7d".into(), used_fraction: 0.1, resets_at: None }],
            fetched_at: now,
        };
        assert_eq!(usage_format::summary(&usage), "5h 9% · 7d 10%");
    }

    #[test]
    fn headline_returns_the_providers_default_account_when_usage_is_present() {
        let mut snapshot = AccountsSnapshot::default();
        snapshot.accounts.insert(
            AccountProvider::Claude,
            AccountRow {
                identity: AccountIdentity::new("cli@x", None),
                usage: Some(AccountUsage {
                    windows: vec![UsageWindow { label: "5h".into(), used_fraction: 0.5, resets_at: None }],
                    fetched_at: at(0.0),
                }),
                ..AccountRow::default()
            },
        );
        snapshot.accounts.insert(
            AccountProvider::Codex,
            AccountRow { identity: AccountIdentity::new("codex@x", None), ..AccountRow::default() },
        );

        assert_eq!(
            snapshot.headline(AccountProvider::Claude).map(|(row, _)| row.identity.email.as_str()),
            Some("cli@x")
        );
        assert_eq!(snapshot.headline(AccountProvider::Codex), None);
        assert_eq!(snapshot.headline(AccountProvider::Antigravity), None);
    }

    #[test]
    fn usage_below_seventy_percent_stays_normal() {
        assert_eq!(UsageSeverity::of(0.0), UsageSeverity::Normal);
        assert_eq!(UsageSeverity::of(0.69), UsageSeverity::Normal);
    }

    #[test]
    fn usage_from_seventy_percent_turns_warning_below_ninety() {
        assert_eq!(UsageSeverity::of(0.7), UsageSeverity::Warning);
        assert_eq!(UsageSeverity::of(0.89), UsageSeverity::Warning);
    }

    #[test]
    fn usage_from_ninety_percent_turns_danger() {
        assert_eq!(UsageSeverity::of(0.9), UsageSeverity::Danger);
        assert_eq!(UsageSeverity::of(0.93), UsageSeverity::Danger);
        assert_eq!(UsageSeverity::of(1.2), UsageSeverity::Danger);
    }
}
