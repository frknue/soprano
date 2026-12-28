//! View behavior, headless (`SettingsWindowTransitionTests`, the view parts of
//! `SettingsConfigWritingTests`, `NotificationSettingsTests`, and the usage popover).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext};
use soprano_accounts::chrono::{Duration, Utc};
use soprano_accounts::models::{
    AccountIdentity, AccountList, AccountProvider, AccountRow, AccountUsage, AccountsSnapshot, UsageWindow,
};
use soprano_accounts::presentation::PageAction;
use soprano_accounts::{AccountsSource, SnapshotObserver};
use soprano_config::{AppSettings, ConfigStore, DefaultKeybindings, Severity, config_file};
use soprano_types::{AgentCatalog, DefaultAgents};

use crate::notifications::NotificationAuthorization;
use crate::usage_popover::{AccountUsagePopover, UsagePopoverEvent};
use crate::view::{Recording, SettingsEvent, SettingsView};
use crate::{NotificationStatusProvider, SettingsTab};

/// An accounts source that records what the usage popover asks of it.
#[derive(Default)]
struct FakeAccounts {
    snapshot: RefCell<AccountsSnapshot>,
    calls: RefCell<Vec<String>>,
    observers: RefCell<BTreeMap<String, SnapshotObserver>>,
}

impl FakeAccounts {
    fn new(snapshot: AccountsSnapshot) -> Rc<Self> {
        Rc::new(Self { snapshot: RefCell::new(snapshot), ..Self::default() })
    }

    fn publish(&self, next: AccountsSnapshot) {
        *self.snapshot.borrow_mut() = next.clone();
        let observers: Vec<SnapshotObserver> = self.observers.borrow().values().cloned().collect();
        for observer in observers {
            observer(&next);
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }

    fn record(&self, call: String) {
        self.calls.borrow_mut().push(call);
    }
}

impl AccountsSource for FakeAccounts {
    fn snapshot(&self) -> AccountsSnapshot {
        self.snapshot.borrow().clone()
    }
    fn add_observer(&self, id: &str, handler: SnapshotObserver) {
        self.observers.borrow_mut().insert(id.to_owned(), handler);
    }
    fn remove_observer(&self, id: &str) {
        self.observers.borrow_mut().remove(id);
    }
    fn refresh(&self, force: bool) {
        self.record(format!("refresh force={force}"));
    }
    fn add_account(&self, provider: AccountProvider) {
        self.record(format!("add {}", provider.raw_value()));
    }
    fn reauthenticate(&self, provider: AccountProvider, account_id: &str) {
        self.record(format!("reauth {} {account_id}", provider.raw_value()));
    }
    fn cancel_login(&self) {
        self.record("cancel".into());
    }
    fn submit_login_code(&self, code: &str) {
        self.record(format!("submit_code {code}"));
        if let Some(pending) = self.snapshot.borrow_mut().pending_login.as_mut() {
            pending.code_submitted = true;
        }
    }
    fn select(&self, provider: AccountProvider, account_id: &str) {
        self.record(format!("select {} {account_id}", provider.raw_value()));
        if let Some(list) = self.snapshot.borrow_mut().lists.get_mut(&provider) {
            list.selected_account_id = Some(account_id.to_owned());
        }
    }
    fn remove(&self, provider: AccountProvider, account_id: &str) {
        self.record(format!("remove {} {account_id}", provider.raw_value()));
    }
    fn redeem_codex_reset(&self, request: soprano_accounts::models::CodexRedemption) {
        self.record(format!("reset {} {}", request.row_id, request.credit_id));
    }
    fn dismiss_error(&self, provider: AccountProvider) {
        self.record(format!("dismiss {}", provider.raw_value()));
    }
}

fn demo_snapshot() -> AccountsSnapshot {
    let now = Utc::now();
    let row = |id: &str, email: &str, plan: &str, windows: &[(&str, f64, i64)]| AccountRow {
        id: id.to_owned(),
        identity: AccountIdentity::new(email, None),
        plan: Some(plan.to_owned()),
        usage: Some(AccountUsage {
            windows: windows
                .iter()
                .map(|(label, fraction, seconds)| UsageWindow {
                    label: (*label).to_owned(),
                    used_fraction: *fraction,
                    resets_at: Some(now + Duration::seconds(*seconds)),
                })
                .collect(),
            resets: None,
            fetched_at: now,
        }),
        ..AccountRow::default()
    };
    let mut lists = BTreeMap::new();
    let mut claude = AccountList::new(AccountProvider::Claude);
    claude.selected_account_id = Some("c1".into());
    claude.accounts.push(row("c1", "ada@example.com", "max", &[("5h", 0.09, 14_040), ("7d", 0.06, 494_400)]));
    claude.accounts.push(row("c2", "work@example.com", "pro", &[("5h", 0.02, 14_040)]));
    lists.insert(AccountProvider::Claude, claude);

    let mut codex = AccountList::new(AccountProvider::Codex);
    codex.selected_account_id = Some("codex-default".into());
    codex.accounts.push(row(
        "codex-default",
        "grace@example.com",
        "team",
        &[("5h", 0.72, 2_820), ("7d", 0.93, 187_200)],
    ));
    lists.insert(AccountProvider::Codex, codex);

    AccountsSnapshot { lists, last_refresh: Some(now - Duration::minutes(4)), ..AccountsSnapshot::default() }
}

/// A switchable notification permission.
struct Permission(RefCell<Option<NotificationAuthorization>>);

impl NotificationStatusProvider for Permission {
    fn authorization(&self) -> Option<NotificationAuthorization> {
        *self.0.borrow()
    }
}

struct Harness {
    view: Entity<SettingsView>,
    store: ConfigStore,
    accounts: Rc<FakeAccounts>,
    permission: Rc<Permission>,
    events: Rc<RefCell<Vec<SettingsEvent>>>,
    _directory: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext) -> (Harness, &mut VisualTestContext) {
    cx.update(soprano_ui::init_for_tests);
    let directory = tempfile::tempdir().expect("temp dir");
    let store = ConfigStore::with_catalog(
        directory.path().join("settings.json"),
        Arc::new(AgentCatalog::new(DefaultAgents::all())),
    );
    store.start(false, &AppSettings::default(), &DefaultKeybindings::config());
    let accounts = FakeAccounts::new(demo_snapshot());
    let permission = Rc::new(Permission(RefCell::new(None)));
    let (view, cx) = cx.add_window_view({
        let store = store.clone();
        let accounts: Rc<dyn AccountsSource> = accounts.clone();
        let permission: Rc<dyn NotificationStatusProvider> = permission.clone();
        move |window, cx| SettingsView::new(store, accounts, permission, window, cx)
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    cx.update({
        let events = events.clone();
        let view = view.clone();
        move |_, cx| {
            cx.subscribe(&view, move |_, event: &SettingsEvent, _| events.borrow_mut().push(event.clone()))
                .detach();
        }
    });
    cx.run_until_parked();
    (Harness { view, store, accounts, permission, events, _directory: directory }, cx)
}

fn file_text(store: &ConfigStore) -> String {
    std::fs::read_to_string(store.file_path()).unwrap_or_default()
}

// MARK: - Closing (SettingsWindowTransitionTests)

#[gpui::test]
fn esc_closes_the_screen(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    cx.simulate_keystrokes("escape");
    assert_eq!(*h.events.borrow(), vec![SettingsEvent::Close]);
}

#[gpui::test]
fn esc_while_recording_the_prefix_ends_the_recording_and_keeps_settings_open(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| view.begin_prefix_recording(window, cx));
    assert!(h.view.read_with(cx, |view, _| view.captures_keys()));

    cx.simulate_keystrokes("escape");
    assert!(h.events.borrow().is_empty());
    assert!(!h.view.read_with(cx, |view, _| view.captures_keys()));
    assert_eq!(h.store.keybindings().prefix_key, "a");

    // Not recording, the same Esc reaches the card and closes Settings.
    cx.simulate_keystrokes("escape");
    assert_eq!(*h.events.borrow(), vec![SettingsEvent::Close]);
}

#[gpui::test]
fn esc_in_the_shortcut_filter_clears_the_query_before_closing(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| {
        view.switch_tab(SettingsTab::KeyboardShortcuts, window, cx);
        view.set_shortcut_query("split", window, cx);
        view.shortcut_query.update(cx, |state, cx| state.focus(window, cx));
    });
    cx.simulate_keystrokes("escape");
    assert!(h.events.borrow().is_empty());
    assert_eq!(h.view.read_with(cx, |view, cx| view.shortcut_query(cx)), "");

    cx.simulate_keystrokes("escape");
    assert_eq!(*h.events.borrow(), vec![SettingsEvent::Close]);
}

#[gpui::test]
fn switching_pages_keeps_one_page_on_screen(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    for tab in SettingsTab::ALL {
        h.view.update_in(cx, |view, window, cx| view.switch_tab(tab, window, cx));
        cx.run_until_parked();
        assert_eq!(h.view.read_with(cx, |view, _| view.current_tab()), tab);
    }
}

// MARK: - Writing (SettingsConfigWritingTests, view parts)

#[gpui::test]
fn recording_a_prefix_key_writes_it_and_shows_it_as_a_control_chord(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| view.begin_prefix_recording(window, cx));
    cx.simulate_keystrokes("b");
    assert_eq!(h.store.keybindings().prefix_key, "b");
    assert!(file_text(&h.store).contains("\"prefixKey\": \"b\""));
    assert!(!h.view.read_with(cx, |view, _| view.captures_keys()));
}

#[gpui::test]
fn a_prefix_key_that_needs_shift_is_refused_and_the_recording_goes_on(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| view.begin_prefix_recording(window, cx));
    cx.simulate_keystrokes("shift-1");
    assert_eq!(h.store.keybindings().prefix_key, "a");
    assert!(h.view.read_with(cx, |view, _| view.recording == Some(Recording::Prefix)));
    // A shifted letter is still that letter.
    cx.simulate_keystrokes("shift-b");
    assert_eq!(h.store.keybindings().prefix_key, "b");
}

#[gpui::test]
fn recording_a_shortcut_rebinds_it_by_id(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| {
        view.switch_tab(SettingsTab::KeyboardShortcuts, window, cx);
        view.begin_binding_recording("new-tab", window, cx);
    });
    assert!(h.view.read_with(cx, |view, _| view.captures_keys()));
    cx.simulate_keystrokes("ctrl-k");
    assert!(file_text(&h.store).contains("\"new-tab\": \"ctrl+k\""), "{}", file_text(&h.store));
    assert!(h.store.resolved().customized_binding_ids.contains("new-tab"));
    assert!(!h.view.read_with(cx, |view, _| view.captures_keys()));
}

#[gpui::test]
fn backspace_while_recording_turns_the_shortcut_off(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| {
        view.switch_tab(SettingsTab::KeyboardShortcuts, window, cx);
        view.begin_binding_recording("new-tab", window, cx);
    });
    cx.simulate_keystrokes("backspace");
    assert!(h.store.resolved().disabled_binding_ids.contains("new-tab"));
}

#[gpui::test]
fn adding_or_removing_a_project_directory_keeps_the_typed_field(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    let folder = h._directory.path().join("project");
    std::fs::create_dir(&folder).expect("folder");
    let path = folder.display().to_string();
    h.view.update_in(cx, |view, window, cx| view.add_project_directory(&path, window, cx));
    cx.run_until_parked();
    assert_eq!(h.store.settings().project_directories, vec![soprano_config::expand_path(&path)]);

    h.view.update_in(cx, |view, window, cx| view.remove_project_directory(0, window, cx));
    cx.run_until_parked();
    assert!(h.store.settings().project_directories.is_empty());
}

#[gpui::test]
fn editing_the_prefix_timeout_clamps_and_writes_the_nested_key(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| {
        view.timeout_input.update(cx, |state, cx| state.set_value("99999", window, cx));
        view.commit_prefix_timeout(window, cx);
    });
    assert_eq!(h.store.keybindings().prefix_timeout_ms, 5000);
    assert!(file_text(&h.store).contains("\"prefixTimeoutMs\": 5000"));
    let shown = h.view.read_with(cx, |view, cx| view.timeout_input.read(cx).value().to_string());
    assert_eq!(shown, "5000");

    // Text that is not a number reverts to the value in force.
    h.view.update_in(cx, |view, window, cx| {
        view.timeout_input.update(cx, |state, cx| state.set_value("soon", window, cx));
        view.commit_prefix_timeout(window, cx);
    });
    let shown = h.view.read_with(cx, |view, cx| view.timeout_input.read(cx).value().to_string());
    assert_eq!(shown, "5000");
}

#[gpui::test]
fn a_breakage_that_changes_no_values_still_raises_a_banner_on_the_open_screen(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    assert!(h.view.read_with(cx, |view, _| view.snapshot.issues().is_empty()));

    config_file::write("{\n  \"theme\":\n}", h.store.file_path()).expect("write");
    h.store.reload_from_disk();
    // Values are untouched on purpose — only the issue list moved.
    assert_eq!(h.store.settings(), AppSettings::default());
    cx.run_until_parked();

    let issues = h.view.read_with(cx, |view, _| view.snapshot.issues());
    let error = issues.iter().find(|issue| issue.severity == Severity::Error).expect("an error");
    assert_eq!(error.line, Some(3));
}

#[gpui::test]
fn a_config_problem_is_shown_on_the_settings_screen_instead_of_failing_silently(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    config_file::write("{ \"theme\": \"no-such-theme\" }", h.store.file_path()).expect("write");
    h.store.reload_from_disk();
    cx.run_until_parked();
    let issues = h.view.read_with(cx, |view, _| view.snapshot.issues());
    assert!(
        issues
            .iter()
            .any(|issue| issue.severity == Severity::Warning && issue.message.contains("no-such-theme"))
    );
}

#[gpui::test]
fn the_reset_button_removes_the_key_so_the_default_applies(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| {
        view.write(true, crate::general::STATUS_BAR_UPTIME_KEY, window, cx)
    });
    assert!(h.store.settings().status_bar_uptime);
    h.view.update_in(cx, |view, window, cx| view.reset(crate::general::STATUS_BAR_UPTIME_KEY, window, cx));
    assert!(!h.store.settings().status_bar_uptime);
    assert!(!file_text(&h.store).contains("\"uptime\""));
}

#[gpui::test]
fn the_notification_line_follows_the_permission_the_app_reports(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    assert_eq!(h.view.read_with(cx, |view, _| view.authorization), None);
    *h.permission.0.borrow_mut() = Some(NotificationAuthorization::Denied);
    h.view.update(cx, |view, cx| view.notification_authorization_changed(cx));
    assert_eq!(h.view.read_with(cx, |view, _| view.authorization), Some(NotificationAuthorization::Denied));
}

// MARK: - Usage popover

#[gpui::test]
fn the_usage_popover_follows_the_accounts_switches_in_one_click_and_opens_manage_accounts(
    cx: &mut TestAppContext,
) {
    cx.update(soprano_ui::init_for_tests);
    let accounts = FakeAccounts::new(demo_snapshot());
    let (popover, cx) = cx.add_window_view({
        let accounts: Rc<dyn AccountsSource> = accounts.clone();
        move |window, cx| AccountUsagePopover::new(accounts, window, cx)
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    cx.update({
        let events = events.clone();
        let popover = popover.clone();
        move |_, cx| {
            cx.subscribe(&popover, move |_, event: &UsagePopoverEvent, _| events.borrow_mut().push(*event))
                .detach();
        }
    });

    let mut next = accounts.snapshot();
    next.is_refreshing = true;
    accounts.publish(next.clone());
    cx.run_until_parked();
    assert_eq!(popover.read_with(cx, |popover, _| popover.snapshot().clone()), next);

    popover.update(cx, |popover, cx| popover.perform(PageAction::Refresh, cx));
    popover.update(cx, |popover, cx| {
        popover.perform(PageAction::Select(AccountProvider::Claude, "c2".into()), cx)
    });
    popover.update(cx, |popover, cx| popover.perform(PageAction::ManageAccounts, cx));

    assert_eq!(accounts.calls(), vec!["refresh force=true", "select claude c2"]);
    assert_eq!(*events.borrow(), vec![UsagePopoverEvent::ManageAccounts]);
    assert_eq!(
        popover.read_with(cx, |p, _| p.snapshot().list(AccountProvider::Claude).selected_account_id),
        Some("c2".into())
    );

    // Closing releases the observer.
    cx.update(|window, _| window.remove_window());
    drop(popover);
    cx.cx.update(|_| {});
    cx.run_until_parked();
    assert!(accounts.observers.borrow().is_empty());
}

#[gpui::test]
fn opening_accounts_settings_refreshes_and_supports_switching(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| view.switch_tab(SettingsTab::Accounts, window, cx));
    assert_eq!(h.accounts.calls(), vec!["refresh force=false"]);

    h.view.update_in(cx, |view, window, cx| {
        view.perform_account_action(
            PageAction::Select(AccountProvider::Claude, "c2".into()),
            None,
            window,
            cx,
        );
    });
    assert_eq!(h.accounts.calls(), vec!["refresh force=false", "select claude c2"]);
}

#[gpui::test]
fn a_banked_reset_requires_an_explicit_click_in_the_confirmation(cx: &mut TestAppContext) {
    use soprano_accounts::models::{BankedReset, BankedResets};
    let (h, cx) = open(cx);
    let mut snapshot = h.accounts.snapshot();
    let codex = snapshot.lists.get_mut(&AccountProvider::Codex).unwrap();
    codex.accounts[0].usage.as_mut().unwrap().resets = Some(BankedResets {
        available: 1,
        credits: vec![BankedReset {
            id: "gift".into(),
            title: "Full reset".into(),
            expires_at: Some(Utc::now() + Duration::days(1)),
        }],
    });
    h.accounts.publish(snapshot);
    h.view.update_in(cx, |view, window, cx| view.switch_tab(SettingsTab::Accounts, window, cx));
    cx.run_until_parked();
    let click = |cx: &mut VisualTestContext, id: &'static str| {
        let bounds = cx.debug_bounds(id).unwrap_or_else(|| panic!("missing {id}"));
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    };
    assert!(cx.debug_bounds("account-Open Claude Usage-claude-usage").is_some());
    let button = "account-Use reset…-1-0-reset-0";
    click(cx, button);
    assert!(h.view.read_with(cx, |view, _| view.is_confirming()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(!h.view.read_with(cx, |view, _| view.is_confirming()));
    assert_eq!(h.accounts.calls(), ["refresh force=false"]);
    click(cx, button);
    click(cx, "dialog-button-0");
    assert_eq!(h.accounts.calls(), ["refresh force=false", "reset codex-default gift"]);
}

#[gpui::test]
fn submitting_an_antigravity_login_code_forwards_it_and_clears_the_input(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| view.switch_tab(SettingsTab::Accounts, window, cx));
    let mut pending = h.accounts.snapshot();
    pending.pending_login = Some(soprano_accounts::models::PendingLogin {
        provider: AccountProvider::Antigravity,
        account_id: None,
        sign_in_url: Some("https://accounts.google.com/o/oauth2/auth?state=x".into()),
        needs_code: true,
        code_submitted: false,
    });
    h.accounts.publish(pending);
    cx.run_until_parked();

    h.view.update_in(cx, |view, window, cx| {
        view.login_code_input.update(cx, |state, cx| state.set_value("  4/0A-code-123  ", window, cx));
        view.submit_login_code(window, cx);
    });
    assert_eq!(h.accounts.calls(), vec!["refresh force=false", "submit_code 4/0A-code-123"]);
    assert_eq!(h.view.read_with(cx, |view, cx| view.login_code_input.read(cx).value().to_string()), "");
}

#[gpui::test]
fn a_usage_card_with_many_windows_stays_inside_a_short_window_with_its_footer_in_view(
    cx: &mut TestAppContext,
) {
    cx.update(soprano_ui::init_for_tests);
    let mut snapshot = demo_snapshot();
    let now = Utc::now();
    let row = snapshot
        .lists
        .get_mut(&AccountProvider::Claude)
        .and_then(|list| list.accounts.first_mut())
        .expect("claude row");
    row.usage = Some(AccountUsage {
        windows: (0..30)
            .map(|n| UsageWindow {
                label: format!("w{n}"),
                used_fraction: 0.2,
                resets_at: Some(now + Duration::hours(1)),
            })
            .collect(),
        resets: None,
        fetched_at: now,
    });
    let accounts = FakeAccounts::new(snapshot);
    /// The card as the status bar shows it: in an `anchored` overlay, which lays its child
    /// out at its content size rather than the window's.
    struct Host(Entity<AccountUsagePopover>);
    impl gpui::Render for Host {
        fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            use gpui::{ParentElement as _, Styled as _};
            gpui::div().size_full().child(
                gpui::anchored()
                    .anchor(gpui::Anchor::BottomRight)
                    .position(gpui::point(gpui::px(780.), gpui::px(390.)))
                    .snap_to_window_with_margin(gpui::px(8.))
                    .child(self.0.clone()),
            )
        }
    }
    let (_host, cx) = cx.add_window_view({
        let accounts: Rc<dyn AccountsSource> = accounts.clone();
        move |window, cx| {
            let card = gpui::AppContext::new(cx, |cx| AccountUsagePopover::new(accounts, window, cx));
            Host(card)
        }
    });
    cx.simulate_resize(gpui::size(gpui::px(800.), gpui::px(400.)));
    cx.run_until_parked();
    let card = cx.debug_bounds("usage-card").expect("card drawn");
    let footer = cx.debug_bounds("usage-card-footer").expect("footer drawn");
    assert!(card.top() >= gpui::px(0.) && card.size.height <= gpui::px(400.), "card is {card:?}");
    assert!(
        footer.bottom() <= card.bottom() && footer.size.height > gpui::px(20.),
        "footer {footer:?} card {card:?}"
    );
}

#[gpui::test]
fn editing_the_resize_step_clamps_and_writes_a_number(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| {
        view.resize_input.update(cx, |state, cx| state.set_value("40", window, cx));
        view.commit_resize_step(window, cx);
    });
    assert_eq!(h.store.keybindings().resize_tick_percent, 25.0);
    assert!(file_text(&h.store).contains("\"resizeTickPercent\": 25"), "{}", file_text(&h.store));
    assert!(h.store.issues().is_empty());
}

#[gpui::test]
fn esc_closes_settings_when_the_shortcut_filter_holds_a_query_but_lacks_focus(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |view, window, cx| {
        view.switch_tab(SettingsTab::KeyboardShortcuts, window, cx);
        view.set_shortcut_query("split", window, cx);
        view.focus_handle(cx).focus(window, cx);
    });
    cx.simulate_keystrokes("escape");
    assert_eq!(*h.events.borrow(), vec![SettingsEvent::Close]);
    assert_eq!(h.view.read_with(cx, |view, cx| view.shortcut_query(cx)), "split");
}

#[gpui::test]
fn committing_the_clamped_number_fixes_an_out_of_range_value_in_the_file(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    assert!(h.store.write(99999, crate::general::PREFIX_TIMEOUT_KEY));
    cx.run_until_parked();
    assert_eq!(h.store.keybindings().prefix_timeout_ms, 5000);
    assert!(!h.store.issues().is_empty());
    // The field shows the clamped value; committing it as shown writes it.
    h.view.update_in(cx, |view, window, cx| view.commit_prefix_timeout(window, cx));
    assert!(file_text(&h.store).contains("\"prefixTimeoutMs\": 5000"), "{}", file_text(&h.store));
    assert!(h.store.issues().is_empty());
}

fn backdrop_corner() -> gpui::Point<gpui::Pixels> {
    gpui::point(gpui::px(2.), gpui::px(2.))
}

#[gpui::test]
fn a_click_on_the_bare_backdrop_closes_settings(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    cx.simulate_click(backdrop_corner(), gpui::Modifiers::none());
    assert_eq!(*h.events.borrow(), vec![SettingsEvent::Close]);
}

/// The page scrolls under an overlay that draws the scrollbar; a tile under it still takes
/// its click.
#[gpui::test]
fn the_agent_setup_page_creates_a_library_toggles_it_and_opens_its_instructions(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    h.view.update_in(cx, |v, w, cx| v.switch_tab(SettingsTab::AgentSetup, w, cx));
    cx.run_until_parked();
    let click = |cx: &mut VisualTestContext, id: &'static str| {
        let bounds = cx.debug_bounds(id).unwrap_or_else(|| panic!("missing {id}"));
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    };
    click(cx, "shared-setup-empty");
    assert!(h.store.settings().shared_agent_setup);
    let library = soprano_launch::setup::AgentSetup::beside(h.store.file_path());
    assert!(library.inventory().unwrap().skills.is_empty());
    click(cx, "shared-setup-toggle");
    assert!(!h.store.settings().shared_agent_setup);
    click(cx, "setup-edit-instructions");
    assert!(h.events.borrow().contains(&SettingsEvent::EditLibraryFile(library.instructions())));
}

#[gpui::test]
fn clicking_a_theme_tile_writes_the_theme(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    let tile = cx.debug_bounds("settings-theme-nord").expect("the Nord tile is drawn");
    cx.simulate_click(tile.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(h.store.settings().theme_id, "nord");
    assert!(file_text(&h.store).contains("\"theme\": \"nord\""), "{}", file_text(&h.store));
    assert!(h.events.borrow().is_empty());
}

#[gpui::test]
fn adding_a_destination_on_the_machines_page_writes_it_and_an_invalid_one_says_why(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    let checked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    h.view.update_in(cx, |view, window, cx| {
        let checked = checked.clone();
        view.set_machine_checker(Arc::new(move |machine| {
            checked.lock().unwrap().push(machine.name.clone());
            soprano_launch::MachineCheck::Ready { tmux: Some("tmux 3.4".into()), system: "Linux".into() }
        }));
        view.switch_tab(SettingsTab::Machines, window, cx);
        view.machine_input.update(cx, |state, cx| state.set_value("me@vps", window, cx));
    });
    h.view.update_in(cx, |view, window, cx| {
        let text = view.machine_input.read(cx).value().to_string();
        view.add_machine(&text, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        h.store.snapshot().resolved.machines.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        ["vps"]
    );
    assert_eq!(*checked.lock().unwrap(), ["vps"]);
    h.view.read_with(cx, |view, cx| {
        assert_eq!(view.machine_input.read(cx).value().to_string(), "");
        assert!(matches!(
            view.machine_status.get("vps"),
            Some(crate::view::MachineStatus::Checked(check)) if check.summary() == "Connected · Linux · tmux 3.4"
        ));
    });

    let before = file_text(&h.store);
    h.view.update_in(cx, |view, window, cx| view.add_machine("-oProxyCommand=evil", window, cx));
    cx.run_until_parked();
    assert_eq!(file_text(&h.store), before);
    h.view.read_with(cx, |view, _| {
        let notice = view.machine_notice.clone().expect("a reason under the field");
        assert!(notice.is_error, "{notice:?}");
    });
}

#[gpui::test]
fn clicking_reauthenticate_in_usage_popover_starts_reauth_and_opens_accounts_settings(
    cx: &mut TestAppContext,
) {
    cx.update(soprano_ui::init_for_tests);
    let mut snapshot = demo_snapshot();
    let expired = &mut snapshot.lists.get_mut(&AccountProvider::Claude).unwrap().accounts[1];
    expired.usage = None;
    expired.problem = Some("Session expired; re-authenticate".into());
    expired.removable = true;

    let accounts = FakeAccounts::new(snapshot);
    let (popover, cx) = cx.add_window_view({
        let accounts: Rc<dyn AccountsSource> = accounts.clone();
        move |window, cx| AccountUsagePopover::new(accounts, window, cx)
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    cx.update({
        let events = events.clone();
        let popover = popover.clone();
        move |_, cx| {
            cx.subscribe(&popover, move |_, event: &UsagePopoverEvent, _| events.borrow_mut().push(*event))
                .detach();
        }
    });
    cx.run_until_parked();

    let button = cx.debug_bounds("usage-reauth-claude-1-c2").expect("re-authenticate button drawn");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();

    assert_eq!(accounts.calls(), vec!["reauth claude c2"]);
    assert_eq!(*events.borrow(), vec![UsagePopoverEvent::ManageAccounts]);
}

#[gpui::test]
fn opening_and_dismissing_confirmation_dialogs_does_not_accumulate_subscriptions(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    let baseline = h.view.read_with(cx, |v, _| v.subscription_count());
    let confirmation = || soprano_accounts::presentation::AccountConfirmation {
        title: "Remove account".into(),
        message: "Remove this saved account?".into(),
        confirm_title: "Remove",
        action: soprano_accounts::presentation::PageAction::Remove(AccountProvider::Claude, "c1".into()),
    };

    for _ in 0..3 {
        h.view.update_in(cx, |v, w, cx| {
            v.perform_account_action(
                soprano_accounts::presentation::PageAction::Remove(AccountProvider::Claude, "c1".into()),
                Some(confirmation()),
                w,
                cx,
            );
        });
        cx.run_until_parked();
        assert!(h.view.read_with(cx, |v, _| v.is_confirming()));
        assert_eq!(h.view.read_with(cx, |v, _| v.subscription_count()), baseline);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!h.view.read_with(cx, |v, _| v.is_confirming()));
        assert_eq!(h.view.read_with(cx, |v, _| v.subscription_count()), baseline);
    }
}

#[gpui::test]
fn directory_reachability_and_import_notes_are_cached_asynchronously(cx: &mut TestAppContext) {
    let (h, cx) = open(cx);
    let existing = tempfile::tempdir().expect("existing dir");
    let existing_path = existing.path().display().to_string();
    let missing_path = existing.path().join("does-not-exist").display().to_string();

    h.store.write(serde_json::json!([existing_path, missing_path]), &["projectDirectories"]);
    cx.run_until_parked();
    h.view.read_with(cx, |view, _| {
        assert_eq!(view.directory_reachability.get(&existing_path), Some(&true));
        assert_eq!(view.directory_reachability.get(&missing_path), Some(&false));
    });

    // Agent Setup caches import-notes.txt presence in the background.
    let library = soprano_launch::setup::AgentSetup::beside(h.store.file_path());
    library.create(None).expect("create library");
    std::fs::write(library.root.join("import-notes.txt"), "Imported notes").expect("write notes");
    h.view.update_in(cx, |v, w, cx| v.switch_tab(SettingsTab::AgentSetup, w, cx));
    cx.run_until_parked();
    assert!(h.view.read_with(cx, |v, _| v.library_page.has_import_notes));
}
