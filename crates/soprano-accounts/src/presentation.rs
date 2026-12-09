//! Plain presentation data for the status bar's usage segment, the one-click
//! account switcher / usage popover, and Settings ▸ Accounts.

use crate::controller::{AccountsController, SnapshotObserver};
use crate::models::{
    AccountList, AccountProvider, AccountRow, AccountsSnapshot, Timestamp, UsageSeverity, UsageWindow,
    seconds_between, usage_format,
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
    fn select(&self, provider: AccountProvider, account_id: Option<&str>);
    fn remove(&self, provider: AccountProvider, account_id: &str);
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
    fn select(&self, provider: AccountProvider, account_id: Option<&str>) {
        AccountsController::select(self, provider, account_id);
    }
    fn remove(&self, provider: AccountProvider, account_id: &str) {
        AccountsController::remove(self, provider, account_id);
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
    OpenSignInUrl(String),
    /// `None` switches back to System default; `Some(id)` switches to that added account.
    Select(AccountProvider, Option<String>),
    Remove(AccountProvider, String),
    DismissError(AccountProvider),
    ManageAccounts,
}

impl PageAction {
    /// Runs controller-backed actions directly. UI-only actions
    /// (`ManageAccounts`, `OpenSignInUrl`) are handled by the view.
    pub fn perform(&self, accounts: &dyn AccountsSource) {
        match self {
            Self::Refresh => accounts.refresh(true),
            Self::Add(provider) => accounts.add_account(*provider),
            Self::Reauthenticate(provider, id) => accounts.reauthenticate(*provider, id),
            Self::CancelLogin => accounts.cancel_login(),
            Self::SubmitLoginCode(code) => accounts.submit_login_code(code),
            Self::Select(provider, id) => accounts.select(*provider, id.as_deref()),
            Self::Remove(provider, id) => accounts.remove(*provider, id),
            Self::DismissError(provider) => accounts.dismiss_error(*provider),
            Self::OpenSignInUrl(_) | Self::ManageAccounts => {}
        }
    }
}

/// A confirmation prompt before removing a saved account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalConfirmation {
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
    pub confirmation: Option<RemovalConfirmation>,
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
    /// Shown when no provider has a signed-in default or added account.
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
    pub is_system_default: bool,
    pub show_default_prefix: bool,
    pub is_selected: bool,
    pub has_problem: bool,
    pub tooltip: String,
    /// Present when clicking this row switches to it in one click.
    pub select_action: Option<PageAction>,
    /// Empty: show "no usage data".
    pub windows: Vec<UsageCardLine>,
}

pub const USAGE_CARD_NO_USAGE: &str = "no usage data";
pub const USAGE_CARD_SYSTEM_DEFAULT_PREFIX: &str = "Default · ";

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
            let rows = card_rows(list, now);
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

fn card_rows(list: &AccountList, now: &Timestamp) -> Vec<UsageCardRow> {
    let mut raw: Vec<(bool, &AccountRow)> = Vec::new();
    if let Some(default_row) = list.system_default.as_ref()
        && (default_row.is_signed_in() || (!list.accounts.is_empty() && list.selected_account_id.is_none()))
    {
        raw.push((true, default_row));
    }
    for row in &list.accounts {
        raw.push((false, row));
    }
    let multi = raw.len() > 1;
    raw.into_iter()
        .map(|(is_system_default, row)| {
            let is_selected = if is_system_default {
                list.selected_account_id.is_none()
            } else {
                list.selected_account_id.as_deref() == Some(row.id.as_str())
            };
            card_row(list.provider, row, is_system_default, multi, is_selected, now)
        })
        .collect()
}

fn card_row(
    provider: AccountProvider,
    row: &AccountRow,
    is_system_default: bool,
    multi: bool,
    is_selected: bool,
    now: &Timestamp,
) -> UsageCardRow {
    let problem = row.problem.clone().filter(|problem| !problem.is_empty());
    let email = &row.identity.email;
    let name = if email.is_empty() {
        if is_system_default { "System default".to_owned() } else { problem.clone().unwrap_or_default() }
    } else {
        email.clone()
    };
    let can_select = !is_selected && problem.is_none();
    let select_action =
        can_select.then(|| PageAction::Select(provider, (!is_system_default).then(|| row.id.clone())));
    let tooltip = match (&problem, can_select, &row.organization_name) {
        (Some(problem), _, _) => problem.clone(),
        (None, true, Some(org)) => format!("Switch to {name} · {org}"),
        (None, true, None) => format!("Switch to {name}"),
        (None, false, Some(org)) => format!("{name} · {org}"),
        (None, false, None) => name.clone(),
    };
    UsageCardRow {
        id: row.id.clone(),
        name,
        is_system_default,
        show_default_prefix: is_system_default && multi && !email.is_empty(),
        is_selected,
        has_problem: problem.is_some(),
        tooltip,
        select_action,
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
        let sections = AccountProvider::ALL.into_iter().map(|p| build_section(snapshot, p)).collect();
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
            "Switching updates Claude Code's login for this computer. Your original login is kept as System default."
        }
        AccountProvider::Codex => {
            "Added accounts use isolated CODEX_HOME folders for new Codex panes and chats while sharing config, skills, and sessions with ~/.codex."
        }
        AccountProvider::Antigravity => {
            "Switching updates the Antigravity CLI (agy) login in your OS keyring. Your original login is kept as System default."
        }
    }
}

fn build_section(snapshot: &AccountsSnapshot, provider: AccountProvider) -> AccountSection {
    let list = snapshot.list(provider);
    let any_pending = snapshot.pending_login.is_some();
    let error = snapshot.errors.get(&provider).map(|message| SectionError {
        title: "Account action failed",
        message: message.clone(),
        dismiss: AccountButton::plain("Dismiss", PageAction::DismissError(provider)),
    });

    let body = if let Some(reason) = &list.unavailable_reason {
        SectionBody::Unavailable(reason.clone())
    } else {
        let mut entries = Vec::new();
        if let Some(default_row) = &list.system_default {
            let is_selected = list.selected_account_id.is_none();
            entries.push(build_entry(provider, default_row, true, is_selected, any_pending));
        }
        for row in &list.accounts {
            let is_selected = list.selected_account_id.as_deref() == Some(row.id.as_str());
            entries.push(build_entry(provider, row, false, is_selected, any_pending));
        }
        if entries.is_empty() {
            SectionBody::Placeholder("No accounts yet.")
        } else {
            SectionBody::Rows(entries)
        }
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
                    ..AccountButton::plain("Open Sign-In Page", PageAction::OpenSignInUrl(url.clone()))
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
    }
}

fn build_entry(
    provider: AccountProvider,
    row: &AccountRow,
    is_system_default: bool,
    is_selected: bool,
    any_pending: bool,
) -> AccountEntry {
    let email = &row.identity.email;
    let title = if email.is_empty() { "System default".to_owned() } else { email.clone() };
    let badge = (is_system_default && !email.is_empty()).then_some("System default");
    let problem = row.problem.clone().filter(|p| !p.is_empty());

    let mut meta = Vec::new();
    if let Some(plan) = row.plan.as_deref().filter(|p| !p.is_empty()) {
        meta.push(plan.to_owned());
    }
    if let Some(org) = row.organization_name.as_deref().filter(|o| !o.is_empty()) {
        meta.push(org.to_owned());
    }
    if let Some(usage) = &row.usage {
        let summary = usage_format::summary(usage);
        if !summary.is_empty() {
            meta.push(summary);
        }
    }
    let subtitle = (!meta.is_empty()).then(|| meta.join(" · "));

    let can_select = !is_selected && !any_pending && (is_system_default || problem.is_none());
    let select_action =
        can_select.then(|| PageAction::Select(provider, (!is_system_default).then(|| row.id.clone())));

    let mut buttons = Vec::new();
    if !is_system_default {
        buttons.push(AccountButton {
            is_enabled: !any_pending,
            ..AccountButton::plain("Re-authenticate", PageAction::Reauthenticate(provider, row.id.clone()))
        });
        buttons.push(AccountButton {
            is_enabled: !any_pending,
            is_destructive: true,
            confirmation: Some(RemovalConfirmation {
                title: format!("Remove {title}?"),
                message: format!(
                    "Soprano will remove its saved {} login for {title}.{}",
                    provider.display_name(),
                    if is_selected { " Your System default login will become active." } else { "" }
                ),
                confirm_title: "Remove",
                action: PageAction::Remove(provider, row.id.clone()),
            }),
            ..AccountButton::plain("Remove", PageAction::Remove(provider, row.id.clone()))
        });
    }

    AccountEntry {
        id: row.id.clone(),
        title,
        badge,
        subtitle,
        has_problem: problem.is_some(),
        problem,
        is_selected,
        select_action,
        buttons,
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::models::{AccountIdentity, AccountUsage, SYSTEM_DEFAULT_ROW_ID, timestamp_from_seconds};

    #[test]
    fn status_usage_formats_each_providers_active_account() {
        let now = timestamp_from_seconds(1_000.0).unwrap();
        let mut snapshot = AccountsSnapshot::default();
        let mut claude = AccountList::new(AccountProvider::Claude);
        claude.system_default = Some(AccountRow {
            id: SYSTEM_DEFAULT_ROW_ID.into(),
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
        });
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
                fetched_at: now,
            }),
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
        claude.system_default = Some(AccountRow {
            id: SYSTEM_DEFAULT_ROW_ID.into(),
            identity: AccountIdentity::new("first@example.com", None),
            ..AccountRow::default()
        });
        claude.accounts.push(AccountRow {
            id: "c2".into(),
            identity: AccountIdentity::new("second@example.com", None),
            ..AccountRow::default()
        });
        snapshot.lists.insert(AccountProvider::Claude, claude);

        let card = UsageCard::build(&snapshot, &now);
        assert_eq!(card.providers.len(), 1);
        let rows = &card.providers[0].rows;
        assert_eq!(rows.len(), 2);
        assert!(rows[0].is_selected);
        assert!(rows[0].show_default_prefix);
        assert_eq!(rows[0].select_action, None);

        assert!(!rows[1].is_selected);
        assert_eq!(
            rows[1].select_action,
            Some(PageAction::Select(AccountProvider::Claude, Some("c2".into())))
        );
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
}
