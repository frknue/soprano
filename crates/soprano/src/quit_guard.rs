//! ⌘Q has to be meant: the first press only shows a hint, a second press or holding the keys
//! quits. ⌘Q sits beside ⌘W and ⌘A, and a slip would end every running agent. Quits nobody
//! presses by accident (the menu item, the window's close button, the Dock, logging out) are
//! not held back; unsaved files are asked about after this, in `MainView::request_quit`.

use std::time::{Duration, Instant};

use gpui::{
    App, AppContext as _, Context, Entity, Global, IntoElement, ParentElement, Render, Styled, Task, Window,
    div,
};
use soprano_ui::ActiveSopranoTheme;

/// How long ⌘Q has to be held to quit.
const HOLD: Duration = Duration::from_secs(1);
/// How long after the last ⌘Q the hint shows and a second press quits. Longer than macOS's
/// slowest delay before a held key repeats (1.8 s), so holding works at every setting.
const PROMPT: Duration = Duration::from_secs(2);

/// What asked the app to quit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitSource {
    /// The menu item or the window's close button.
    Explicit,
    /// ⌘Q; `repeat` while the keys stay down after the first press.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Chord { repeat: bool },
}

impl QuitSource {
    /// The source of the Quit action being handled. GPUI's actions do not say what triggered
    /// them, so this reads the event AppKit is delivering: ⌘Q reaches the action through the
    /// focused window's keymap or, without one, as the menu item's key equivalent.
    #[cfg(target_os = "macos")]
    pub fn current() -> Self {
        use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSEventType};

        let event = objc2::MainThreadMarker::new()
            .and_then(|main_thread| NSApplication::sharedApplication(main_thread).currentEvent());
        match event {
            // Return on the open menu's item is a key press too, but not with ⌘.
            Some(event)
                if event.r#type() == NSEventType::KeyDown
                    && event.modifierFlags().contains(NSEventModifierFlags::Command) =>
            {
                Self::Chord { repeat: event.isARepeat() }
            }
            _ => Self::Explicit,
        }
    }

    /// Only macOS has a ⌘Q; elsewhere the window's close button quits.
    #[cfg(not(target_os = "macos"))]
    pub fn current() -> Self {
        Self::Explicit
    }
}

/// The app's one guard. It is also the hint: every window draws it over its content.
pub struct QuitGuard {
    /// When the ⌘Q that is waiting for a second one was pressed.
    pressed: Option<Instant>,
    expiry: Option<Task<()>>,
}

struct InstalledGuard(Entity<QuitGuard>);

impl Global for InstalledGuard {}

impl QuitGuard {
    pub fn install(cx: &mut App) -> Entity<Self> {
        let guard = cx.new(|_| Self { pressed: None, expiry: None });
        cx.set_global(InstalledGuard(guard.clone()));
        guard
    }

    /// The hint for a window's root to draw last.
    pub fn hint(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<InstalledGuard>().map(|guard| guard.0.clone())
    }

    /// Whether a quit from `source` goes ahead now.
    pub fn allows(&mut self, source: QuitSource, cx: &mut Context<Self>) -> bool {
        let now = cx.background_executor().now();
        let quits = match (source, self.pressed) {
            (QuitSource::Explicit, _) | (QuitSource::Chord { repeat: false }, Some(_)) => true,
            (QuitSource::Chord { repeat: true }, Some(pressed)) => now.duration_since(pressed) >= HOLD,
            (QuitSource::Chord { repeat: false }, None) => {
                self.pressed = Some(now);
                cx.notify();
                false
            }
            // Keys still down from before: from quitting the app that was in front, or from the
            // quit that is now asking about unsaved files.
            (QuitSource::Chord { repeat: true }, None) => return false,
        };
        if quits {
            self.reset(cx);
        } else {
            self.expiry = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(PROMPT).await;
                this.update(cx, |this, cx| this.reset(cx)).ok();
            }));
        }
        quits
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.expiry = None;
        if self.pressed.take().is_some() {
            cx.notify();
        }
    }
}

impl Render for QuitGuard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pressed.is_none() {
            return div().into_any_element();
        }
        let hint = soprano_ui::floating::key_hint(["⌘Q"], "Press again or hold to quit", cx.soprano_theme());
        // At the top, over the tab rows: a browser pane's page draws above everything here.
        div()
            .absolute()
            .top(cx.soprano_theme().z(12.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(soprano_ui::motion::fade_in(hint, "quit-hint-fade", cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    const PRESS: QuitSource = QuitSource::Chord { repeat: false };
    const REPEAT: QuitSource = QuitSource::Chord { repeat: true };

    fn guard(cx: &mut TestAppContext) -> Entity<QuitGuard> {
        cx.update(QuitGuard::install)
    }

    fn allows(guard: &Entity<QuitGuard>, source: QuitSource, cx: &mut TestAppContext) -> bool {
        guard.update(cx, |guard, cx| guard.allows(source, cx))
    }

    fn shows_hint(guard: &Entity<QuitGuard>, cx: &mut TestAppContext) -> bool {
        guard.read_with(cx, |guard, _| guard.pressed.is_some())
    }

    fn wait(milliseconds: u64, cx: &mut TestAppContext) {
        cx.executor().advance_clock(Duration::from_millis(milliseconds));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn one_press_shows_the_hint_and_a_second_one_quits(cx: &mut TestAppContext) {
        let guard = guard(cx);
        assert!(!allows(&guard, PRESS, cx));
        assert!(shows_hint(&guard, cx));
        wait(1500, cx);
        assert!(allows(&guard, PRESS, cx));
        assert!(!shows_hint(&guard, cx));
    }

    #[gpui::test]
    fn a_press_long_after_the_first_starts_over(cx: &mut TestAppContext) {
        let guard = guard(cx);
        assert!(!allows(&guard, PRESS, cx));
        wait(2100, cx);
        assert!(!shows_hint(&guard, cx));
        assert!(!allows(&guard, PRESS, cx));
    }

    #[gpui::test]
    fn holding_the_keys_quits_after_a_second(cx: &mut TestAppContext) {
        let guard = guard(cx);
        assert!(!allows(&guard, PRESS, cx));
        wait(500, cx);
        assert!(!allows(&guard, REPEAT, cx));
        wait(400, cx);
        assert!(!allows(&guard, REPEAT, cx));
        wait(100, cx);
        assert!(allows(&guard, REPEAT, cx));
    }

    #[gpui::test]
    fn keys_held_since_before_the_first_press_never_quit(cx: &mut TestAppContext) {
        let guard = guard(cx);
        for _ in 0..30 {
            assert!(!allows(&guard, REPEAT, cx));
            wait(100, cx);
        }
        assert!(!shows_hint(&guard, cx));
    }

    #[gpui::test]
    fn the_menu_and_the_close_button_quit_at_once(cx: &mut TestAppContext) {
        let guard = guard(cx);
        assert!(allows(&guard, QuitSource::Explicit, cx));
        assert!(!allows(&guard, PRESS, cx));
        assert!(allows(&guard, QuitSource::Explicit, cx));
        assert!(!shows_hint(&guard, cx));
    }
}
