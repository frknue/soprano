//! The status bar's usage & account switcher popover: per provider (Claude, Codex,
//! Antigravity), every account with its usage bars and one-click switching, plus
//! Refresh and Manage Accounts…. It follows the accounts source while open, so
//! switches and refreshes update live.
//!
//! ```text
//! Claude
//! ● ada@example.com
//!   5h      ▬▭▭▭▭    9%  3h 54m
//!   7d      ▬▭▭▭▭    6%  5d 17h
//! ○ work@example.com              (one click to switch)
//!   5h      ▭▭▭▭▭    0%
//! ──────────────────────────────
//! [Refresh]     [Manage Accounts…]
//! ```

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, FontWeight,
    Hsla, IntoElement, KeyDownEvent, ParentElement, Render, Styled, Task, Window, div, prelude::*,
};
use soprano_accounts::AccountsSource;
use soprano_accounts::models::{AccountsSnapshot, UsageSeverity};
use soprano_accounts::presentation::{
    PageAction, USAGE_CARD_NO_USAGE, UsageCard, UsageCardLine, UsageCardRow,
};
use soprano_ui::button::{Button, ButtonSize};
use soprano_ui::fonts::{self, size};
use soprano_ui::{ActiveSopranoTheme, SopranoTheme};

use crate::pages::account_mark;

/// The card's width.
pub const USAGE_POPOVER_WIDTH: f32 = 340.0;
const INSET: f32 = 14.0;
const WINDOW_LABEL_WIDTH: f32 = 52.0;
const WIDE_WINDOW_LABEL_WIDTH: f32 = 84.0;
const PERCENT_WIDTH: f32 = 36.0;
const BAR_WIDTH: f32 = 64.0;

/// What the host does for the popover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsagePopoverEvent {
    /// "Manage Accounts…": close the popover and open Settings ▸ Accounts.
    ManageAccounts,
}

/// A usage figure's color in the card: muted while there is room, warning from 70 %, error
/// from 90 %.
pub fn usage_percent_color(severity: UsageSeverity, t: &SopranoTheme) -> Hsla {
    match severity {
        UsageSeverity::Normal => t.muted,
        UsageSeverity::Warning => t.approval,
        UsageSeverity::Danger => t.failed,
    }
}

/// The fill of a usage bar.
pub fn usage_bar_color(severity: UsageSeverity, t: &SopranoTheme) -> Hsla {
    usage_percent_color(severity, t)
}

pub struct AccountUsagePopover {
    accounts: Rc<dyn AccountsSource>,
    snapshot: AccountsSnapshot,
    focus_handle: FocusHandle,
    observer_id: String,
    _task: Task<()>,
}

impl EventEmitter<UsagePopoverEvent> for AccountUsagePopover {}
impl EventEmitter<DismissEvent> for AccountUsagePopover {}

impl Focusable for AccountUsagePopover {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl AccountUsagePopover {
    /// A card over `accounts`, following it until the popover is released. Esc and a click
    /// outside emit [`DismissEvent`].
    pub fn new(accounts: Rc<dyn AccountsSource>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let observer_id = format!("soprano-usage-popover-{}", cx.entity_id());
        let (tx, rx) = async_channel::unbounded::<()>();
        accounts.add_observer(
            &observer_id,
            std::sync::Arc::new(move |_: &AccountsSnapshot| {
                let _ = tx.try_send(());
            }),
        );
        let task = cx.spawn_in(window, async move |this, cx| {
            while rx.recv().await.is_ok() {
                while rx.try_recv().is_ok() {}
                let updated = this.update(cx, |this, cx| {
                    this.snapshot = this.accounts.snapshot();
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        let release_accounts = accounts.clone();
        let release_id = observer_id.clone();
        cx.on_release(move |_, _| release_accounts.remove_observer(&release_id)).detach();
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        Self { snapshot: accounts.snapshot(), accounts, focus_handle, observer_id, _task: task }
    }

    /// The snapshot on screen.
    pub fn snapshot(&self) -> &AccountsSnapshot {
        &self.snapshot
    }

    /// The observer id this popover registered with the accounts source.
    pub fn observer_id(&self) -> &str {
        &self.observer_id
    }

    pub(crate) fn perform(&mut self, action: PageAction, cx: &mut Context<Self>) {
        if action == PageAction::ManageAccounts {
            cx.emit(UsagePopoverEvent::ManageAccounts);
            return;
        }
        let open_accounts = matches!(action, PageAction::Reauthenticate(..));
        action.perform(&*self.accounts);
        self.snapshot = self.accounts.snapshot();
        if open_accounts {
            cx.emit(UsagePopoverEvent::ManageAccounts);
        }
        cx.notify();
    }

    fn row(
        &self,
        provider_key: &str,
        index: usize,
        row: &UsageCardRow,
        t: &SopranoTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label_width = if row.windows.iter().any(|line| line.label.len() > 7) {
            WIDE_WINDOW_LABEL_WIDTH
        } else {
            WINDOW_LABEL_WIDTH
        };
        let windows: Vec<AnyElement> = if let Some(problem) = &row.problem {
            vec![
                div()
                    .text_size(t.z(size::META))
                    .text_color(t.failed)
                    .child(problem.clone())
                    .into_any_element(),
            ]
        } else if row.windows.is_empty() {
            vec![
                div()
                    .text_size(t.z(size::META))
                    .text_color(t.muted)
                    .child(row.status_note.clone().unwrap_or_else(|| USAGE_CARD_NO_USAGE.to_owned()))
                    .into_any_element(),
            ]
        } else {
            row.windows.iter().map(|line| Self::usage_line(line, label_width, t)).collect()
        };
        let mark_column = t.z(8. + 8.);
        let row_id = gpui::SharedString::from(format!("usage-row-{provider_key}-{index}-{}", row.id));
        let name_id = gpui::SharedString::from(format!("usage-name-{provider_key}-{index}-{}", row.id));
        let reauth_id = gpui::SharedString::from(format!("usage-reauth-{provider_key}-{index}-{}", row.id));
        let select_action = row.select_action.clone();
        let reauth_action = row.reauth_action.clone();
        let reauth_enabled = row.reauth_enabled;
        let can_switch = select_action.is_some();

        let container = div()
            .id(row_id)
            .flex()
            .flex_col()
            .w_full()
            .gap(t.z(4.))
            .px(t.z(8.))
            .py(t.z(6.))
            .rounded(t.z(6.))
            .when(row.is_selected, |d| d.bg(t.foreground.opacity(if t.is_dark() { 0.06 } else { 0.04 })))
            .when(can_switch, |d| d.cursor_pointer().hover(|s| s.bg(t.hover)))
            .when_some(select_action, |d, action| {
                d.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.perform(action.clone(), cx);
                }))
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(t.z(8.))
                    .min_w_0()
                    .child(account_mark(row.is_selected, row.has_problem, t))
                    .child(
                        div()
                            .id(name_id)
                            .flex()
                            .flex_row()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(t.z(size::ROW))
                            .tooltip(soprano_ui::tooltip::tooltip(row.tooltip.clone()))
                            .child(
                                div()
                                    .truncate()
                                    .text_color(t.foreground)
                                    .when(row.is_selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .child(row.name.clone()),
                            ),
                    )
                    .when_some(reauth_action, |header, action| {
                        let reauth_selector = reauth_id.to_string();
                        header.child(
                            div().flex_none().debug_selector(move || reauth_selector.clone()).child(
                                Button::new(reauth_id, "Re-authenticate")
                                    .primary()
                                    .size(ButtonSize::Xs)
                                    .disabled(!reauth_enabled)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.perform(action.clone(), cx);
                                    })),
                            ),
                        )
                    }),
            )
            .child(div().flex().flex_col().gap(t.z(3.)).pl(mark_column).children(windows));

        container.into_any_element()
    }

    /// One window: its label, a bar filled to the share used, the percentage in the severity
    /// color, and the time until it resets.
    fn usage_line(line: &UsageCardLine, label_width: f32, t: &SopranoTheme) -> AnyElement {
        let share = line.fraction.clamp(0.0, 1.0) as f32;
        let filled = if share > 0.0 { (BAR_WIDTH * share).round().max(4.0) } else { 0.0 };
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(t.z(8.))
            .text_size(t.z(size::META))
            .child(div().min_w(t.z(label_width)).text_color(t.muted).child(line.label.clone()))
            .child(
                div()
                    .relative()
                    .w(t.z(BAR_WIDTH))
                    .h(t.z(4.))
                    .rounded(t.z(2.))
                    .bg(t.foreground.opacity(if t.is_dark() { 0.12 } else { 0.08 }))
                    .when(filled > 0.0, |bar| {
                        bar.child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .h_full()
                                .w(t.z(filled))
                                .rounded(t.z(2.))
                                .bg(usage_bar_color(line.severity, t)),
                        )
                    }),
            )
            .child(
                div()
                    .w(t.z(PERCENT_WIDTH))
                    .flex()
                    .justify_end()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(usage_percent_color(line.severity, t))
                    .child(line.percent.clone()),
            )
            .when_some(line.reset.clone(), |row, reset| {
                row.child(div().ml(t.z(2.)).text_color(t.muted).child(reset))
            })
            .into_any_element()
    }
}

impl Render for AccountUsagePopover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.soprano_theme().clone();
        let now = soprano_accounts::chrono::Utc::now();
        let card = UsageCard::build(&self.snapshot, &now);

        let mut content: Vec<AnyElement> = Vec::new();
        for (index, provider) in card.providers.iter().enumerate() {
            if index > 0 {
                content.push(div().h(t.z(1.)).w_full().my(t.z(10.)).bg(t.border).into_any_element());
            }
            let provider_key = provider.provider.raw_value();
            let rows: Vec<AnyElement> = provider
                .rows
                .iter()
                .enumerate()
                .map(|(row_index, row)| self.row(provider_key, row_index, row, &t, cx))
                .collect();
            content.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(t.z(4.))
                    .child(
                        div()
                            .px(t.z(8.))
                            .pb(t.z(2.))
                            .text_size(t.z(size::UI))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child(provider.provider.display_name()),
                    )
                    .when_some(provider.error.clone(), |col, error| {
                        col.child(
                            div()
                                .px(t.z(8.))
                                .pb(t.z(2.))
                                .text_size(t.z(size::META))
                                .text_color(t.failed)
                                .child(error),
                        )
                    })
                    .child(div().flex().flex_col().gap(t.z(2.)).children(rows))
                    .into_any_element(),
            );
        }
        if let Some(empty) = card.empty_text {
            content.push(
                div()
                    .px(t.z(8.))
                    .text_size(t.z(size::ROW))
                    .text_color(t.muted)
                    .child(empty)
                    .into_any_element(),
            );
        }

        let refresh_action = card.refresh.action.clone();
        let manage_action = card.manage_accounts.action.clone();
        let max_height = (window.viewport_size().height - t.z(64.)).max(t.z(160.));
        div()
            .id("account-usage-popover")
            .track_focus(&self.focus_handle)
            .key_context("SopranoUsagePopover")
            .flex()
            .flex_col()
            .w(t.z(USAGE_POPOVER_WIDTH))
            .max_h(max_height)
            .debug_selector(|| "usage-card".to_owned())
            .rounded(t.z(8.))
            .border_1()
            .border_color(t.border)
            .bg(t.popover)
            .shadow_lg()
            .overflow_hidden()
            .font_family(fonts::UI_FONT_FAMILY)
            .text_color(t.foreground)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(DismissEvent);
                }
            }))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .child(
                div()
                    .id("account-usage-popover-body")
                    .flex()
                    .flex_col()
                    .flex_shrink(1.)
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(t.z(INSET - 8.))
                    .py(t.z(INSET - 4.))
                    .children(content),
            )
            .child(div().h(t.z(1.)).w_full().bg(t.border))
            .child(
                div()
                    .debug_selector(|| "usage-card-footer".to_owned())
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(t.z(8.))
                    .px(t.z(INSET))
                    .pt(t.z(10.))
                    .pb(t.z(10.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(t.z(8.))
                            .child(
                                Button::new("usage-refresh", card.refresh.title)
                                    .size(ButtonSize::Xs)
                                    .disabled(!card.refresh.is_enabled)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.perform(refresh_action.clone(), cx);
                                    })),
                            )
                            .child(div().text_size(t.z(size::META)).text_color(t.dim).child(card.updated)),
                    )
                    .child(
                        Button::new("usage-manage", card.manage_accounts.title)
                            .primary()
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.perform(manage_action.clone(), cx);
                            })),
                    ),
            )
    }
}
