//! Multi-account models and usage formatting for Claude, Codex, and Antigravity.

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

/// Serializes `Timestamp` as Unix epoch seconds (f64) so `chrono` needs no `serde` feature.
pub(crate) mod timestamp_serde {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    use super::{Timestamp, seconds_since_epoch, timestamp_from_seconds};

    pub fn serialize<S: Serializer>(date: &Timestamp, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f64(seconds_since_epoch(date))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        let seconds = f64::deserialize(deserializer)?;
        timestamp_from_seconds(seconds).ok_or_else(|| D::Error::custom("timestamp out of range"))
    }

    pub mod option {
        use super::*;

        pub fn serialize<S: Serializer>(date: &Option<Timestamp>, serializer: S) -> Result<S::Ok, S::Error> {
            match date {
                Some(ts) => serializer.serialize_some(&seconds_since_epoch(ts)),
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<Timestamp>, D::Error> {
            let seconds = Option::<f64>::deserialize(deserializer)?;
            seconds
                .map(|s| timestamp_from_seconds(s).ok_or_else(|| D::Error::custom("timestamp out of range")))
                .transpose()
        }
    }

    pub mod map {
        use super::*;

        pub fn serialize<S: Serializer>(
            map: &BTreeMap<String, Timestamp>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            let raw: BTreeMap<&String, f64> = map.iter().map(|(k, v)| (k, seconds_since_epoch(v))).collect();
            serde::Serialize::serialize(&raw, serializer)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<BTreeMap<String, Timestamp>, D::Error> {
            let raw = BTreeMap::<String, f64>::deserialize(deserializer)?;
            raw.into_iter()
                .map(|(k, s)| {
                    timestamp_from_seconds(s)
                        .map(|ts| (k, ts))
                        .ok_or_else(|| D::Error::custom("timestamp out of range"))
                })
                .collect()
        }
    }
}

/// An LLM provider whose accounts Soprano manages and switches.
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

    /// Same email (case-insensitively), and the same organization when both sides name one.
    pub fn matches(&self, other: &Self) -> bool {
        if !self.email.eq_ignore_ascii_case(&other.email) {
            return false;
        }
        match (&self.organization_id, &other.organization_id) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }
}

/// One rate-limit window, such as the 5-hour or the weekly limit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    /// Short label: "5h", "7d", "7d opus".
    pub label: String,
    /// Share of the window used: 0…1, above 1 when a plan allows overage.
    pub used_fraction: f64,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "timestamp_serde::option")]
    pub resets_at: Option<Timestamp>,
}

/// One provider-granted reset, distinct from a scheduled usage window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BankedReset {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "timestamp_serde::option")]
    pub expires_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BankedResets {
    /// The provider may return fewer details than the number available.
    pub available: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credits: Vec<BankedReset>,
}

/// Pins a confirmation to one login, workspace and grant even if the active account changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexRedemption {
    pub row_id: String,
    pub identity: AccountIdentity,
    pub credit_id: String,
}

/// The provider's rate-limit report for one account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountUsage {
    pub windows: Vec<UsageWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets: Option<BankedResets>,
    #[serde(with = "timestamp_serde")]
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

/// Shown on an account row whose stored login is missing.
pub const PROBLEM_SIGNED_OUT: &str = "Signed out; re-authenticate";
/// Shown on an account row whose refresh token or session expired or was rejected.
pub const PROBLEM_SESSION_EXPIRED: &str = "Session expired; re-authenticate";

/// One account row for a provider.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AccountRow {
    pub id: String,
    pub identity: AccountIdentity,
    pub organization_name: Option<String>,
    /// The subscription tier as the provider names it ("max", "pro", "team").
    pub plan: Option<String>,
    pub added_at: Option<Timestamp>,
    pub usage: Option<AccountUsage>,
    /// Why usage could not be loaded while the account itself is still signed in
    /// (for example, rate-limited or offline).
    pub usage_notice: Option<String>,
    /// Something the user has to act on, such as "Signed out; re-authenticate"
    /// or "Session expired; re-authenticate".
    pub problem: Option<String>,
    /// Whether this account can be re-authenticated and removed from Soprano's list
    /// (`false` for Codex's `~/.codex` login, which lives in the user's home folder).
    pub removable: bool,
}

impl AccountRow {
    pub fn is_signed_in(&self) -> bool {
        !self.identity.email.is_empty()
    }
}

/// A browser OAuth sign-in currently running in the background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingLogin {
    pub provider: AccountProvider,
    /// `None` while adding a new account; `Some(id)` while re-authenticating one.
    pub account_id: Option<String>,
    /// The URL printed by the CLI, once seen, so the user can reopen it.
    pub sign_in_url: Option<String>,
    /// True when the CLI requires pasting an authorization code or callback URL
    /// back into stdin (e.g. Antigravity `agy login` manual code fallback).
    pub needs_code: bool,
    /// True once the user has submitted a code and the CLI is exchanging it.
    pub code_submitted: bool,
}

/// One provider's flat list of accounts.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountList {
    pub provider: AccountProvider,
    pub accounts: Vec<AccountRow>,
    /// The active account's `id`.
    pub selected_account_id: Option<String>,
    /// Set when the underlying credential store cannot be read.
    pub unavailable_reason: Option<String>,
}

impl AccountList {
    pub fn new(provider: AccountProvider) -> Self {
        Self { provider, accounts: Vec::new(), selected_account_id: None, unavailable_reason: None }
    }

    /// The currently active row (the selected account, else the first row).
    pub fn selected_row(&self) -> Option<&AccountRow> {
        if let Some(id) = self.selected_account_id.as_deref()
            && let Some(row) = self.accounts.iter().find(|row| row.id == id)
        {
            return Some(row);
        }
        self.accounts.first()
    }

    /// True when the provider has at least one signed-in account.
    pub fn has_signed_in_account(&self) -> bool {
        self.accounts.iter().any(AccountRow::is_signed_in)
    }
}

/// Everything the status bar, usage switcher popover, and Settings ▸ Accounts render.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AccountsSnapshot {
    pub lists: BTreeMap<AccountProvider, AccountList>,
    pub pending_login: Option<PendingLogin>,
    pub redeeming: Option<CodexRedemption>,
    pub last_reset: Option<CodexRedemption>,
    pub errors: BTreeMap<AccountProvider, String>,
    pub is_refreshing: bool,
    pub last_refresh: Option<Timestamp>,
}

impl AccountsSnapshot {
    pub fn list(&self, provider: AccountProvider) -> AccountList {
        self.lists.get(&provider).cloned().unwrap_or_else(|| AccountList::new(provider))
    }

    /// The active account and its usage for `provider`, when signed in and usage is known.
    pub fn headline(&self, provider: AccountProvider) -> Option<(&AccountRow, &AccountUsage)> {
        let list = self.lists.get(&provider)?;
        let row = list.selected_row()?;
        Some((row, row.usage.as_ref()?))
    }

    /// True when any provider has at least one signed-in account.
    pub fn has_any_account(&self) -> bool {
        self.lists.values().any(AccountList::has_signed_in_account)
    }
}

/// Text for usage figures, shared by the status bar, usage popover, and Settings.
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
            resets: None,
            fetched_at: now,
        };
        assert_eq!(usage_format::summary(&usage), "5h 9% · 7d 10%");
    }

    #[test]
    fn headline_returns_the_selected_account_when_usage_is_present() {
        let mut snapshot = AccountsSnapshot::default();
        let mut claude = AccountList::new(AccountProvider::Claude);
        claude.accounts.push(AccountRow {
            id: "a1".into(),
            identity: AccountIdentity::new("first@x", None),
            usage: Some(AccountUsage {
                windows: vec![UsageWindow { label: "5h".into(), used_fraction: 0.9, resets_at: None }],
                resets: None,
                fetched_at: at(0.0),
            }),
            removable: true,
            ..AccountRow::default()
        });
        claude.accounts.push(AccountRow {
            id: "a2".into(),
            identity: AccountIdentity::new("second@x", None),
            usage: Some(AccountUsage {
                windows: vec![UsageWindow { label: "5h".into(), used_fraction: 0.2, resets_at: None }],
                resets: None,
                fetched_at: at(0.0),
            }),
            removable: true,
            ..AccountRow::default()
        });
        claude.selected_account_id = Some("a2".into());
        snapshot.lists.insert(AccountProvider::Claude, claude);

        assert_eq!(
            snapshot
                .headline(AccountProvider::Claude)
                .map(|(row, u)| (row.identity.email.as_str(), u.tightest().unwrap().used_fraction)),
            Some(("second@x", 0.2))
        );
        assert_eq!(snapshot.headline(AccountProvider::Codex), None);
    }

    #[test]
    fn identity_matches_case_insensitively_and_compares_org_when_both_present() {
        let a = AccountIdentity::new("Ada@Example.com", Some("org-1".into()));
        let b = AccountIdentity::new("ada@example.com", Some("org-1".into()));
        let c = AccountIdentity::new("ada@example.com", Some("org-2".into()));
        let d = AccountIdentity::new("ada@example.com", None);
        assert!(a.matches(&b));
        assert!(!a.matches(&c));
        assert!(a.matches(&d));
    }

    #[test]
    fn usage_severity_thresholds_trigger_at_seventy_and_ninety_percent() {
        assert_eq!(UsageSeverity::of(0.69), UsageSeverity::Normal);
        assert_eq!(UsageSeverity::of(0.7), UsageSeverity::Warning);
        assert_eq!(UsageSeverity::of(0.89), UsageSeverity::Warning);
        assert_eq!(UsageSeverity::of(0.9), UsageSeverity::Danger);
    }
}
