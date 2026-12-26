//! The Settings card over a throwaway settings.json, with demo machines and project
//! folders: `cargo run -p soprano-settings --example settings_demo`.
//!
//! `-- --snapshot /abs/dir [--size 1280x860] [--appearance dark|light] [--click PAGE:X,Y]…`
//! writes every page (and each screenful below its fold) as PNGs into the folder and quits, for
//! visual QA without looking at the screen. `--click 4:600,250` clicks there on the fourth
//! page before it is written.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, AsyncWindowContext, Bounds, Context, Entity, IntoElement, ParentElement, Render,
    Styled, Window, WindowBounds, WindowOptions, div, point, px, size,
};
use gpui_component::Root;
use soprano_accounts::models::{
    AccountIdentity, AccountList, AccountProvider, AccountRow, AccountUsage, AccountsSnapshot, UsageWindow,
};
use soprano_accounts::{AccountsSource, SnapshotObserver};
use soprano_config::{AppSettings, ConfigStore, DefaultKeybindings};
use soprano_launch::MachineCheck;
use soprano_settings::{NotificationAuthorization, SettingsEvent, SettingsTab, SettingsView};
use soprano_types::Machine;
use soprano_ui::snapshot::{self, Args};
use soprano_ui::{ActiveSopranoTheme, SopranoAssets};

/// The window's content: the app's canvas with Settings over it, zoomed like the app's root.
struct DemoRoot {
    settings: Entity<SettingsView>,
}

impl Render for DemoRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        cx.soprano_theme().apply_to_window(window);
        div().relative().size_full().bg(cx.soprano_theme().canvas).child(self.settings.clone())
    }
}

/// The clicks `--click PAGE:X,Y` asks for: made on that page (counted from 1) before it is
/// written.
fn clicks(args: &Args) -> Vec<(usize, f32, f32)> {
    args.rest
        .iter()
        .map(|(flag, value)| {
            assert_eq!(flag, "--click", "unknown option {flag}");
            let (page, at) = value.split_once(':').expect("--click PAGE:X,Y");
            let (x, y) = at.split_once(',').expect("--click PAGE:X,Y");
            (
                page.parse().expect("--click page"),
                x.parse().expect("--click x"),
                y.parse().expect("--click y"),
            )
        })
        .collect()
}

/// A settings.json that puts every kind of row on screen: two machines, two project folders
/// (one of them missing), a patched and a declared agent, and a rebound, a switched-off and a
/// conflicting shortcut.
fn seed_settings(directory: &Path) {
    let projects = directory.join("projects");
    std::fs::create_dir_all(&projects).expect("the demo folder is writable");
    let text = serde_json::json!({
        "projectDirectories": [projects.display().to_string(), "/Volumes/archive/clients"],
        "machines": [
            { "name": "vps", "destination": "ada@vps.example", "sshArgs": ["-p", "2222"], "directory": "~/work" },
            { "name": "pi" },
        ],
        "agents": [
            { "id": "claude-code", "args": ["--model", "opus"] },
            { "id": "aider", "name": "Aider", "command": "aider", "launchKey": "cmd+7" },
        ],
        "keybindings": {
            "bindings": { "new-tab": "ctrl+k", "next-window": "ctrl+k", "split-vertical": null },
        },
    });
    std::fs::write(directory.join("settings.json"), format!("{text:#}\n"))
        .expect("settings.json is writable");
}

/// Machine checks that never run `ssh`.
fn demo_machine_check(machine: &Machine) -> MachineCheck {
    match machine.name.as_str() {
        "pi" => MachineCheck::Unreachable {
            message: "ssh: connect to host pi port 22: Operation timed out".into(),
        },
        _ => MachineCheck::Ready { tmux: Some("tmux 3.4".into()), system: "Linux".into() },
    }
}

/// Writes each page, then each further screenful of it until scrolling changes nothing.
async fn write_snapshots(
    settings: Entity<SettingsView>,
    directory: PathBuf,
    clicks: Vec<(usize, f32, f32)>,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(&directory)?;
    for (index, tab) in SettingsTab::ALL.into_iter().enumerate() {
        settings.update_in(cx, |view, window, cx| view.switch_tab(tab, window, cx))?;
        snapshot::redraw(cx).await;
        for &(_, x, y) in clicks.iter().filter(|(page, ..)| *page == index + 1) {
            cx.update(|window, cx| snapshot::click(point(px(x), px(y)), window, cx))?;
            snapshot::redraw(cx).await;
        }
        let mut previous = None;
        for screen in 0..12 {
            snapshot::redraw(cx).await;
            let frame = cx.update(|window, _| snapshot::pixels(window))??;
            if previous.as_ref() == Some(&frame) {
                break;
            }
            previous = Some(frame);
            let name = tab.title().to_lowercase().replace(' ', "-");
            let path = directory.join(format!("{}-{name}-{screen}.png", index + 1));
            cx.update(|window, _| snapshot::write_png(window, &path))??;
            cx.update(|window, cx| {
                let viewport = window.viewport_size();
                let middle = point(viewport.width * 0.6, viewport.height * 0.5);
                snapshot::scroll(middle, viewport.height * 0.7, window, cx)
            })?;
        }
    }
    Ok(())
}

/// Demo accounts for the Accounts settings page.
struct DemoAccounts(AccountsSnapshot);

impl AccountsSource for DemoAccounts {
    fn snapshot(&self) -> AccountsSnapshot {
        self.0.clone()
    }
    fn add_observer(&self, _: &str, _: SnapshotObserver) {}
    fn remove_observer(&self, _: &str) {}
    fn refresh(&self, _: bool) {}
    fn add_account(&self, _: AccountProvider) {}
    fn reauthenticate(&self, _: AccountProvider, _: &str) {}
    fn cancel_login(&self) {}
    fn submit_login_code(&self, _: &str) {}
    fn select(&self, _: AccountProvider, _: &str) {}
    fn remove(&self, _: AccountProvider, _: &str) {}
    fn redeem_codex_reset(&self, _: soprano_accounts::models::CodexRedemption) {}
    fn dismiss_error(&self, _: AccountProvider) {}
}

fn demo_accounts() -> Rc<dyn AccountsSource> {
    let now = soprano_accounts::chrono::Utc::now();
    let mut snapshot = AccountsSnapshot { last_refresh: Some(now), ..AccountsSnapshot::default() };
    let mut claude = AccountList::new(AccountProvider::Claude);
    claude.selected_account_id = Some("claude-1".into());
    claude.accounts.push(AccountRow {
        id: "claude-1".into(),
        identity: AccountIdentity::new("ada@example.com", None),
        plan: Some("max".into()),
        removable: true,
        usage: Some(AccountUsage {
            windows: vec![UsageWindow { label: "5h".into(), used_fraction: 0.18, resets_at: None }],
            resets: None,
            fetched_at: now,
        }),
        ..AccountRow::default()
    });
    claude.accounts.push(AccountRow {
        id: "claude-2".into(),
        identity: AccountIdentity::new("work@example.com", None),
        plan: Some("pro".into()),
        removable: true,
        usage_notice: Some("usage rate-limited".into()),
        ..AccountRow::default()
    });
    claude.accounts.push(AccountRow {
        id: "claude-3".into(),
        identity: AccountIdentity::new("expired@example.com", None),
        plan: Some("max".into()),
        problem: Some("Session expired; re-authenticate".into()),
        removable: true,
        ..AccountRow::default()
    });
    snapshot.lists.insert(AccountProvider::Claude, claude);
    let mut codex = AccountList::new(AccountProvider::Codex);
    codex.accounts.push(AccountRow {
        id: "codex-1".into(),
        identity: AccountIdentity::new("work@example.com", Some("demo-workspace".into())),
        plan: Some("plus".into()),
        removable: true,
        usage: Some(AccountUsage {
            windows: vec![UsageWindow { label: "7d".into(), used_fraction: 0.97, resets_at: None }],
            resets: Some(soprano_accounts::models::BankedResets {
                available: 1,
                credits: vec![soprano_accounts::models::BankedReset {
                    id: "demo".into(),
                    title: "Full reset (Weekly + 5 hr)".into(),
                    expires_at: Some(now + soprano_accounts::chrono::Duration::days(5)),
                }],
            }),
            fetched_at: now,
        }),
        ..AccountRow::default()
    });
    snapshot.lists.insert(AccountProvider::Codex, codex);
    Rc::new(DemoAccounts(snapshot))
}

fn main() {
    let args = Args::parse(1280., 860.);
    let clicks = clicks(&args);
    let directory = std::env::temp_dir().join(format!("soprano-settings-demo-{}", std::process::id()));
    seed_settings(&directory);
    let store = ConfigStore::new(directory.join("settings.json"));
    store.start(true, &AppSettings::default(), &DefaultKeybindings::config());
    println!("settings.json: {}", store.file_path().display());

    gpui_platform::application().with_assets(SopranoAssets::from_resources_dir()).run(move |cx: &mut App| {
        soprano_ui::init(cx, &store.settings().theme_id, args.appearance);
        let bounds = Bounds::centered(None, size(px(args.width), px(args.height)), cx);
        let snapshot = args.directory.clone();
        let interactive = snapshot.is_none();
        cx.open_window(
            WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..WindowOptions::default() },
            |window, cx| {
                let notifications = Rc::new(Some(NotificationAuthorization::Authorized));
                let accounts = demo_accounts();
                let view = cx.new(|cx| {
                    let mut view = SettingsView::new(store.clone(), accounts, notifications, window, cx);
                    view.set_machine_checker(Arc::new(demo_machine_check));
                    view
                });
                cx.subscribe(&view, |_, event: &SettingsEvent, cx| match event {
                    SettingsEvent::Close => cx.quit(),
                    SettingsEvent::EditLibraryFile(path) => println!("Open in editor: {}", path.display()),
                    SettingsEvent::OpenSettingsFile { error } => {
                        if let Some(error) = error {
                            eprintln!("could not open settings.json: {error}");
                        }
                    }
                })
                .detach();
                if let Some(directory) = snapshot {
                    let settings = view.clone();
                    window
                        .spawn(cx, async move |cx| {
                            let result = write_snapshots(settings, directory, clicks, cx).await;
                            snapshot::finish(result, cx);
                        })
                        .detach();
                }
                let root = cx.new(|_| DemoRoot { settings: view });
                cx.new(|cx| Root::new(root, window, cx))
            },
        )
        .expect("the demo window opens");
        if interactive {
            cx.activate(true);
        }
    });
}
