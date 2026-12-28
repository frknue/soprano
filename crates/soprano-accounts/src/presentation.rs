//! Plain presentation data for the status bar's usage segment, the one-click
//! account switcher / usage popover, and Settings ▸ Accounts.

use crate::controller::{AccountsController, SnapshotObserver};
use crate::models::{
    AccountList, AccountProvider, AccountRow, AccountsSnapshot, CodexRedemption, Timestamp, UsageSeverity,
    UsageWindow, seconds_between, usage_format,
};

/// What the status bar, usage popover, and Settings ▸ Accounts talk to:
/// `AccountsController` in the app, a fake in tests.
pub trait AccountsSource {
    fn snapshot(&self) -> AccountsSnapshot;
    fn add_observer(&self, id: &str, handler: SnapshotObserver);
    fn remove_observer(&self, id: &str);
    fn refresh(&self, force: bool);
    fn add_account(&self, provider: AccountProvider);
    fn reauthenticate(&self, provider: AccountProvider, account_id: &str);
    fn cancel_login(&self);
    fn submit_login_code(&self, code: &str);
    fn select(&self, provider: AccountProvider, account_id: &str);
    fn remove(&self, provider: AccountProvider, account_id: &str);
    fn redeem_codex_reset(&self, request: CodexRedemption);
    fn dismiss_error(&self, provider: AccountProvider);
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
    fn add_account(&self, provider: AccountProvider) {
        AccountsController::add_account(self, provider);
    }
    fn reauthenticate(&self, provider: AccountProvider, account_id: &str) {
        AccountsController::reauthenticate(self, provider, account_id);
    }
    fn cancel_login(&self) {
        AccountsController::cancel_login(self);
    }
    fn submit_login_code(&self, code: &str) {
        AccountsController::submit_login_code(self, code);
    }
    fn select(&self, provider: AccountProvider, account_id: &str) {
        AccountsController::select(self, provider, account_id);
    }
    fn remove(&self, provider: AccountProvider, account_id: &str) {
        AccountsController::remove(self, provider, account_id);
    }
    fn redeem_codex_reset(&self, request: CodexRedemption) {
        AccountsController::redeem_codex_reset(self, request);
    }
    fn dismiss_error(&self, provider: AccountProvider) {
        AccountsController::dismiss_error(self, provider);
    }
}

/// Every user action a button or clickable account row can trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageAction {
    Refresh,
    Add(AccountProvider),
    Reauthenticate(AccountProvider, String),
    CancelLogin,
    SubmitLoginCode(String),
    OpenUrl(String),
    RedeemCodexReset(CodexRedemption),
    Select(AccountProvider, String),
    Remove(AccountProvider, String),
    DismissError(AccountProvider),
    ManageAccounts,
}

impl PageAction {
    /// Runs controller-backed actions directly. UI-only actions
    /// (`ManageAccounts`, `OpenUrl`) are handled by the view.
    pub fn perform(&self, accounts: &dyn AccountsSource) {
        match self {
            Self::Refresh => accounts.refresh(true),
            Self::Add(provider) => accounts.add_account(*provider),
            Self::Reauthenticate(provider, id) => accounts.reauthenticate(*provider, id),
            Self::CancelLogin => accounts.cancel_login(),
            Self::SubmitLoginCode(code) => accounts.submit_login_code(code),
            Self::Select(provider, id) => accounts.select(*provider, id),
            Self::Remove(provider, id) => accounts.remove(*provider, id),
            Self::RedeemCodexReset(request) => accounts.redeem_codex_reset(request.clone()),
            Self::DismissError(provider) => accounts.dismiss_error(*provider),
            Self::OpenUrl(_) | Self::ManageAccounts => {}
        }
    }
}

/// A confirmation prompt before an irreversible account action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountConfirmation {
    pub title: String,
    pub message: String,
    pub confirm_title: &'static str,
    pub action: PageAction,
}

/// One button in the popover or Settings ▸ Accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountButton {
    pub title: &'static str,
    pub is_enabled: bool,
    pub is_primary: bool,
    pub is_destructive: bool,
    pub action: PageAction,
    pub confirmation: Option<AccountConfirmation>,
}

impl AccountButton {
    fn plain(title: &'static str, action: PageAction) -> Self {
        Self { title, is_enabled: true, is_primary: false, is_destructive: false, action, confirmation: None }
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

/// Each provider's tightest window of its active account (`AccountsSnapshot::headline`);
/// empty when no provider has usage yet.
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

/// The status bar's tooltip on the usage / accounts segment.
pub const STATUS_USAGE_TOOLTIP: &str = "Accounts & usage — click to switch";

// MARK: - Usage & Switcher Popover

/// The status bar's popover: per provider, every account with its usage bars
/// and one-click switching, plus Refresh and Manage Accounts….
#[derive(Debug, Clone, PartialEq)]
pub struct UsageCard {
    pub providers: Vec<UsageCardProvider>,
    /// Shown when no provider has a signed-in account.
    pub empty_text: Option<&'static str>,
    pub updated: String,
    pub refresh: AccountButton,
    pub manage_accounts: AccountButton,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageCardProvider {
    pub provider: AccountProvider,
    pub rows: Vec<UsageCardRow>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageCardRow {
    pub id: String,
    pub name: String,
    pub is_selected: bool,
    pub has_problem: bool,
    /// Actionable problem shown in error tone instead of usage bars (for example,
    /// "Session expired; re-authenticate").
    pub problem: Option<String>,
    /// Secondary line shown when connected (`problem` is `None`) and `windows` is empty.
    pub status_note: Option<String>,
    pub tooltip: String,
    /// Present when clicking this row switches to it in one click.
    pub select_action: Option<PageAction>,
    /// Present when this row has a problem and supports in-app re-authentication.
    pub reauth_action: Option<PageAction>,
    pub reauth_enabled: bool,
    /// Empty when usage isn't available yet or the row has a problem.
    pub windows: Vec<UsageCardLine>,
}

pub const USAGE_CARD_NO_USAGE: &str = "Connected · no usage data";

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
            let Some(list) = snapshot.lists.get(&provider) else { continue };
            let rows = card_rows(list, snapshot, now);
            let error = snapshot.errors.get(&provider).cloned();
            if rows.is_empty() && error.is_none() {
                continue;
            }
            providers.push(UsageCardProvider { provider, rows, error });
        }
        Self {
            empty_text: providers.is_empty().then_some("No signed-in accounts."),
            providers,
            updated: refresh_text(snapshot, now),
            refresh: AccountButton {
                title: if snapshot.is_refreshing { "Refreshing…" } else { "Refresh" },
                is_enabled: !snapshot.is_refreshing,
                ..AccountButton::plain("Refresh", PageAction::Refresh)
            },
            manage_accounts: AccountButton {
                is_primary: true,
                ..AccountButton::plain("Manage Accounts…", PageAction::ManageAccounts)
            },
        }
    }
}

fn card_rows(list: &AccountList, snapshot: &AccountsSnapshot, now: &Timestamp) -> Vec<UsageCardRow> {
    let selected_id = list.selected_row().map(|row| row.id.as_str());
    list.accounts
        .iter()
        .map(|row| {
            let is_selected = selected_id == Some(row.id.as_str());
            card_row(list.provider, row, is_selected, snapshot, now)
        })
        .collect()
}

fn card_row(
    provider: AccountProvider,
    row: &AccountRow,
    is_selected: bool,
    snapshot: &AccountsSnapshot,
    now: &Timestamp,
) -> UsageCardRow {
    let problem = row.problem.clone().filter(|problem| !problem.is_empty());
    let email = &row.identity.email;
    let name = if email.is_empty() { problem.clone().unwrap_or_default() } else { email.clone() };
    let can_select = !is_selected && problem.is_none();
    let select_action = can_select.then(|| PageAction::Select(provider, row.id.clone()));
    let reauth_action =
        (problem.is_some() && row.removable).then(|| PageAction::Reauthenticate(provider, row.id.clone()));
    let reauth_enabled = snapshot.pending_login.is_none();
    let tooltip = match (&problem, can_select, &row.organization_name) {
        (Some(problem), _, _) => problem.clone(),
        (None, true, Some(org)) => format!("Switch to {name} · {org}"),
        (None, true, None) => format!("Switch to {name}"),
        (None, false, Some(org)) => format!("{name} · {org}"),
        (None, false, None) => name.clone(),
    };
    let windows: Vec<UsageCardLine> = if problem.is_some() {
        Vec::new()
    } else {
        row.usage
            .as_ref()
            .map(|usage| usage.windows.iter().map(|window| card_line(window, now)).collect())
            .unwrap_or_default()
    };
    let status_note = if problem.is_none() && windows.is_empty() {
        if snapshot.is_refreshing {
            Some("Loading usage…".to_owned())
        } else if let Some(notice) = row.usage_notice.as_deref().filter(|n| !n.is_empty()) {
            Some(format!("Connected · {notice}"))
        } else {
            Some(USAGE_CARD_NO_USAGE.to_owned())
        }
    } else {
        None
    };
    UsageCardRow {
        id: row.id.clone(),
        name,
        is_selected,
        has_problem: problem.is_some(),
        problem,
        status_note,
        tooltip,
        select_action,
        reauth_action,
        reauth_enabled,
        windows,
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

// MARK: - Settings ▸ Accounts

pub const ACCOUNTS_INTRO: &str = "Manage multiple logins for Claude, Codex, and Antigravity. Click any account here or in the status bar popover to switch immediately.";

#[derive(Debug, Clone, PartialEq)]
pub struct AccountsPage {
    pub intro: &'static str,
    pub updated: String,
    pub refresh: AccountButton,
    pub sections: Vec<AccountSection>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AccountSection {
    pub provider: AccountProvider,
    pub title: &'static str,
    pub note: &'static str,
    pub error: Option<SectionError>,
    pub body: SectionBody,
    pub footer: SectionFooter,
    pub web_resets: Option<AccountButton>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionError {
    pub title: &'static str,
    pub message: String,
    pub dismiss: AccountButton,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SectionBody {
    Unavailable(String),
    Placeholder(&'static str),
    Rows(Vec<AccountEntry>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct AccountEntry {
    pub id: String,
    pub title: String,
    pub badge: Option<&'static str>,
    pub subtitle: Option<String>,
    pub problem: Option<String>,
    pub is_selected: bool,
    pub has_problem: bool,
    pub select_action: Option<PageAction>,
    pub buttons: Vec<AccountButton>,
    pub resets: Vec<(String, AccountButton)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCodeInput {
    pub placeholder: &'static str,
    pub submit_title: &'static str,
    pub submit_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SectionFooter {
    Pending {
        text: String,
        description: &'static str,
        buttons: Vec<AccountButton>,
        code_input: Option<PendingCodeInput>,
    },
    Add(AccountButton),
}

impl AccountsPage {
    pub fn build(snapshot: &AccountsSnapshot, now: &Timestamp) -> Self {
        let sections = AccountProvider::ALL.into_iter().map(|p| build_section(snapshot, p, now)).collect();
        Self {
            intro: ACCOUNTS_INTRO,
            updated: refresh_text(snapshot, now),
            refresh: AccountButton {
                title: if snapshot.is_refreshing { "Refreshing…" } else { "Refresh" },
                is_enabled: !snapshot.is_refreshing,
                ..AccountButton::plain("Refresh", PageAction::Refresh)
            },
            sections,
        }
    }
}

fn provider_note(provider: AccountProvider) -> &'static str {
    match provider {
        AccountProvider::Claude => {
            "Switching updates Claude Code's active login for this computer and restarts open Claude chats."
        }
        AccountProvider::Codex => {
            "Added accounts use isolated CODEX_HOME folders for new Codex panes and chats while sharing config, skills, and sessions with ~/.codex."
        }
        AccountProvider::Antigravity => {
            "Switching updates the Antigravity CLI (agy) login in your OS keyring and restarts open Antigravity chats."
        }
    }
}

fn build_section(snapshot: &AccountsSnapshot, provider: AccountProvider, now: &Timestamp) -> AccountSection {
    let list = snapshot.list(provider);
    let any_pending = snapshot.pending_login.is_some();
    let error = snapshot.errors.get(&provider).map(|message| SectionError {
        title: "Account action failed",
        message: message.clone(),
        dismiss: AccountButton::plain("Dismiss", PageAction::DismissError(provider)),
    });

    let selected_id = list.selected_row().map(|row| row.id.as_str());
    let body = if let Some(reason) = &list.unavailable_reason {
        SectionBody::Unavailable(reason.clone())
    } else if list.accounts.is_empty() {
        SectionBody::Placeholder("No accounts yet.")
    } else {
        SectionBody::Rows(
            list.accounts
                .iter()
                .map(|row| {
                    let is_selected = selected_id == Some(row.id.as_str());
                    build_entry(provider, row, is_selected, snapshot, now)
                })
                .collect(),
        )
    };

    let footer = match &snapshot.pending_login {
        Some(pending) if pending.provider == provider => {
            let text = match &pending.account_id {
                Some(_) => "Re-authenticating in your browser…".to_owned(),
                None => format!("Signing in to {}…", provider.display_name()),
            };
            let mut buttons = Vec::new();
            if let Some(url) = &pending.sign_in_url {
                buttons.push(AccountButton {
                    is_primary: true,
                    ..AccountButton::plain("Open Sign-In Page", PageAction::OpenUrl(url.clone()))
                });
            }
            buttons.push(AccountButton::plain("Cancel", PageAction::CancelLogin));
            let description = if pending.needs_code {
                "Sign in in your browser, then paste the authorization code or callback URL below."
            } else {
                "Finish signing in in your browser, then return to Soprano."
            };
            let code_input = pending.needs_code.then_some(PendingCodeInput {
                placeholder: "Paste authorization code or callback URL",
                submit_title: if pending.code_submitted { "Verifying…" } else { "Submit" },
                submit_enabled: !pending.code_submitted,
            });
            SectionFooter::Pending { text, description, buttons, code_input }
        }
        _ => SectionFooter::Add(AccountButton {
            is_enabled: !any_pending && list.unavailable_reason.is_none(),
            ..AccountButton::plain("Add Account", PageAction::Add(provider))
        }),
    };

    AccountSection {
        provider,
        title: provider.display_name(),
        note: provider_note(provider),
        error,
        body,
        footer,
        web_resets: (provider == AccountProvider::Claude && list.has_signed_in_account()).then(|| {
            AccountButton::plain(
                "Open Claude Usage",
                PageAction::OpenUrl("https://claude.ai/settings/usage".into()),
            )
        }),
    }
}

fn codex_resets(
    row: &AccountRow,
    snapshot: &AccountsSnapshot,
    now: &Timestamp,
    meta: &mut Vec<String>,
) -> Vec<(String, AccountButton)> {
    let redeemed = snapshot.last_reset.as_ref().filter(|r| r.row_id == row.id && r.identity == row.identity);
    if redeemed.is_some() {
        meta.push("Reset redeemed".into());
    }
    let Some(usage) = &row.usage else { return Vec::new() };
    let Some(balance) = &usage.resets else { return Vec::new() };
    let account = match row.identity.organization_id.as_deref() {
        Some(workspace) => format!("{}\nWorkspace {workspace}", row.identity.email),
        None => row.identity.email.clone(),
    };
    let mut resets = Vec::new();
    let mut stale = false;
    for credit in &balance.credits {
        if credit.expires_at.is_some_and(|expiry| expiry <= *now)
            || redeemed.is_some_and(|r| r.credit_id == credit.id)
        {
            stale = true;
            continue;
        }
        let request = CodexRedemption {
            row_id: row.id.clone(),
            identity: row.identity.clone(),
            credit_id: credit.id.clone(),
        };
        let mut label = credit.title.clone();
        let mut details = format!("{account}\n{}", credit.title);
        if let Some(expiry) = credit.expires_at {
            let local = expiry.with_timezone(&chrono::Local);
            let date = local.format("%b %-d, %Y at %H:%M %:z");
            label.push_str(&format!(" · expires {date}"));
            details.push_str(&format!("\nExpires {date}"));
        }
        if !usage.windows.is_empty() {
            details.push_str(&format!("\nUsage now · {}", usage_format::summary(usage)));
        }
        let button =
            if snapshot.redeeming.as_ref() == Some(&request) { "Redeeming…" } else { "Use reset…" };
        let action = PageAction::RedeemCodexReset(request);
        let confirmation = AccountConfirmation {
            title: "Use one Codex reset?".into(),
            message: format!("{details}\n\nThis spends one banked reset and can’t be undone."),
            confirm_title: "Use reset",
            action: action.clone(),
        };
        resets.push((
            label,
            AccountButton {
                is_enabled: snapshot.pending_login.is_none()
                    && !snapshot.is_refreshing
                    && snapshot.redeeming.is_none(),
                confirmation: Some(confirmation),
                ..AccountButton::plain(button, action)
            },
        ));
    }
    if stale {
        meta.push("Refresh to check remaining resets".into());
    } else {
        meta.push(match balance.available {
            1 => "1 reset available".to_owned(),
            n => format!("{n} resets available"),
        });
        if balance.available > resets.len() as u64 {
            meta.push("Refresh to check missing reset details".into());
        }
    }
    resets
}

fn build_entry(
    provider: AccountProvider,
    row: &AccountRow,
    is_selected: bool,
    snapshot: &AccountsSnapshot,
    now: &Timestamp,
) -> AccountEntry {
    let any_pending = snapshot.pending_login.is_some();
    let title = row.identity.email.clone();
    let problem = row.problem.clone().filter(|p| !p.is_empty());

    let mut meta = Vec::new();
    if let Some(plan) = row.plan.as_deref().filter(|p| !p.is_empty()) {
        meta.push(plan.to_owned());
    }
    if let Some(org) = row.organization_name.as_deref().filter(|o| !o.is_empty()) {
        meta.push(org.to_owned());
    }
    if problem.is_none() {
        if let Some(usage) = &row.usage {
            let summary = usage_format::summary(usage);
            if !summary.is_empty() {
                meta.push(summary);
            }
        } else if snapshot.is_refreshing {
            meta.push("loading usage…".to_owned());
        } else if let Some(notice) = row.usage_notice.as_deref().filter(|n| !n.is_empty()) {
            meta.push(notice.to_owned());
        }
    }
    let resets = if provider == AccountProvider::Codex && problem.is_none() {
        codex_resets(row, snapshot, now, &mut meta)
    } else {
        Vec::new()
    };
    let subtitle = (!meta.is_empty()).then(|| meta.join(" · "));

    let can_select = !is_selected && !any_pending && problem.is_none();
    let select_action = can_select.then(|| PageAction::Select(provider, row.id.clone()));

    let mut buttons = Vec::new();
    if row.removable {
        buttons.push(AccountButton {
            is_enabled: !any_pending,
            is_primary: problem.is_some(),
            ..AccountButton::plain("Re-authenticate", PageAction::Reauthenticate(provider, row.id.clone()))
        });
        buttons.push(AccountButton {
            is_enabled: !any_pending,
            is_destructive: true,
            confirmation: Some(AccountConfirmation {
                title: format!("Remove {title}?"),
                message: format!(
                    "Soprano will remove its saved {} login for {title}.",
                    provider.display_name(),
                ),
                confirm_title: "Remove",
                action: PageAction::Remove(provider, row.id.clone()),
            }),
            ..AccountButton::plain("Remove", PageAction::Remove(provider, row.id.clone()))
        });
    }

    let badge = if problem.is_some() {
        Some("Disconnected")
    } else if is_selected {
        Some("Active")
    } else {
        Some("Connected")
    };

    AccountEntry {
        id: row.id.clone(),
        title,
        badge,
        subtitle,
        has_problem: problem.is_some(),
        problem,
        is_selected,
        select_action,
        resets,
        buttons,
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::models::{AccountIdentity, AccountUsage, timestamp_from_seconds};

    #[test]
    fn status_usage_formats_each_providers_active_account() {
        let now = timestamp_from_seconds(1_000.0).unwrap();
        let mut snapshot = AccountsSnapshot::default();
        let mut claude = AccountList::new(AccountProvider::Claude);
        claude.accounts.push(AccountRow {
            id: "c1".into(),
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
                resets: None,
                fetched_at: now,
            }),
            removable: true,
            ..AccountRow::default()
        });
        claude.selected_account_id = Some("c1".into());
        snapshot.lists.insert(AccountProvider::Claude, claude);

        let mut codex = AccountList::new(AccountProvider::Codex);
        codex.accounts.push(AccountRow {
            id: "c2".into(),
            identity: AccountIdentity::new("eric@example.com", None),
            usage: Some(AccountUsage {
                windows: vec![UsageWindow {
                    label: "7d".into(),
                    used_fraction: 0.75,
                    resets_at: Some(now + Duration::hours(128)),
                }],
                resets: None,
                fetched_at: now,
            }),
            removable: true,
            ..AccountRow::default()
        });
        codex.selected_account_id = Some("c2".into());
        snapshot.lists.insert(AccountProvider::Codex, codex);

        assert_eq!(
            status_usage_text(&snapshot, &now).as_deref(),
            Some("Claude 9% · 4h 12m  |  Codex 75% · 5d 8h")
        );
    }

    #[test]
    fn usage_card_enables_one_click_switching_on_inactive_accounts() {
        let now = timestamp_from_seconds(1_000.0).unwrap();
        let mut snapshot = AccountsSnapshot::default();
        let mut claude = AccountList::new(AccountProvider::Claude);
        claude.accounts.push(AccountRow {
            id: "c1".into(),
            identity: AccountIdentity::new("first@example.com", None),
            removable: true,
            ..AccountRow::default()
        });
        claude.accounts.push(AccountRow {
            id: "c2".into(),
            identity: AccountIdentity::new("second@example.com", None),
            removable: true,
            ..AccountRow::default()
        });
        claude.selected_account_id = Some("c1".into());
        snapshot.lists.insert(AccountProvider::Claude, claude);

        let card = UsageCard::build(&snapshot, &now);
        assert_eq!(card.providers.len(), 1);
        let rows = &card.providers[0].rows;
        assert_eq!(rows.len(), 2);
        assert!(rows[0].is_selected);
        assert_eq!(rows[0].select_action, None);

        assert!(!rows[1].is_selected);
        assert_eq!(rows[1].select_action, Some(PageAction::Select(AccountProvider::Claude, "c2".into())));
    }

    #[test]
    fn usage_card_shows_empty_text_when_no_provider_is_signed_in() {
        let now = timestamp_from_seconds(1_000.0).unwrap();
        let card = UsageCard::build(&AccountsSnapshot::default(), &now);
        assert!(card.providers.is_empty());
        assert_eq!(card.empty_text, Some("No signed-in accounts."));
        assert!(card.refresh.is_enabled);
        assert_eq!(card.manage_accounts.action, PageAction::ManageAccounts);
    }

    #[test]
    fn accounts_page_lists_only_the_three_llm_providers() {
        let now = timestamp_from_seconds(1_000.0).unwrap();
        let page = AccountsPage::build(&AccountsSnapshot::default(), &now);
        let titles: Vec<&str> = page.sections.iter().map(|s| s.title).collect();
        assert_eq!(titles, ["Claude", "Codex", "Antigravity"]);
    }

    #[test]
    fn usage_card_and_accounts_page_surface_expired_session_and_connected_usage_notices() {
        let now = timestamp_from_seconds(1_000.0).unwrap();
        let mut snapshot = AccountsSnapshot::default();
        let mut claude = AccountList::new(AccountProvider::Claude);
        claude.accounts.push(AccountRow {
            id: "active".into(),
            identity: AccountIdentity::new("active@example.com", None),
            plan: Some("max".into()),
            usage: Some(AccountUsage {
                windows: vec![UsageWindow { label: "5h".into(), used_fraction: 0.12, resets_at: None }],
                resets: None,
                fetched_at: now,
            }),
            removable: true,
            ..AccountRow::default()
        });
        claude.accounts.push(AccountRow {
            id: "limited".into(),
            identity: AccountIdentity::new("limited@example.com", None),
            plan: Some("pro".into()),
            usage_notice: Some("usage rate-limited".into()),
            removable: true,
            ..AccountRow::default()
        });
        claude.accounts.push(AccountRow {
            id: "expired".into(),
            identity: AccountIdentity::new("backend@datora.de", None),
            plan: Some("max".into()),
            problem: Some("Session expired; re-authenticate".into()),
            removable: true,
            ..AccountRow::default()
        });
        claude.selected_account_id = Some("active".into());
        snapshot.lists.insert(AccountProvider::Claude, claude);

        let card = UsageCard::build(&snapshot, &now);
        let rows = &card.providers[0].rows;
        assert_eq!(rows[0].problem, None);
        assert_eq!(rows[0].status_note, None);
        assert_eq!(rows[0].reauth_action, None);

        assert_eq!(rows[1].problem, None);
        assert_eq!(rows[1].status_note.as_deref(), Some("Connected · usage rate-limited"));
        assert_eq!(
            rows[1].select_action,
            Some(PageAction::Select(AccountProvider::Claude, "limited".into()))
        );
        assert_eq!(rows[1].reauth_action, None);

        assert_eq!(rows[2].problem.as_deref(), Some("Session expired; re-authenticate"));
        assert_eq!(rows[2].status_note, None);
        assert_eq!(rows[2].select_action, None);
        assert_eq!(
            rows[2].reauth_action,
            Some(PageAction::Reauthenticate(AccountProvider::Claude, "expired".into()))
        );
        assert!(rows[2].reauth_enabled);

        let page = AccountsPage::build(&snapshot, &now);
        let SectionBody::Rows(entries) = &page.sections[0].body else { panic!("expected rows") };
        assert_eq!(entries[0].badge, Some("Active"));
        assert_eq!(entries[1].badge, Some("Connected"));
        assert_eq!(entries[1].subtitle.as_deref(), Some("pro · usage rate-limited"));
        assert_eq!(entries[2].badge, Some("Disconnected"));
        assert_eq!(entries[2].problem.as_deref(), Some("Session expired; re-authenticate"));
        assert!(entries[2].buttons[0].is_primary);
        assert_eq!(entries[2].select_action, None);
    }
}
