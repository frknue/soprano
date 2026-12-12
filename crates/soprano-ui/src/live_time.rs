//! One clock for visible elapsed-time labels. An element subscribes during rendering,
//! so going offscreen or ceasing to display a duration releases its subscription.
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, ElementId, Entity, Global, Subscription, Task, WeakEntity, Window,
};

struct Clock {
    _timer: Task<()>,
}

#[derive(Default)]
struct CurrentClock(Option<WeakEntity<Clock>>);
impl Global for CurrentClock {}

fn clock(cx: &mut App) -> Entity<Clock> {
    if let Some(clock) = cx.default_global::<CurrentClock>().0.as_ref().and_then(WeakEntity::upgrade) {
        return clock;
    }
    let clock = cx.new(|cx: &mut Context<Clock>| Clock {
        _timer: cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }),
    });
    cx.default_global::<CurrentClock>().0 = Some(clock.downgrade());
    clock
}

struct Label {
    ticks: Option<(Entity<Clock>, Subscription)>,
    _visibility: Subscription,
}

impl Label {
    fn ticks(cx: &mut Context<Self>) -> (Entity<Clock>, Subscription) {
        let clock = clock(cx);
        let subscription = cx.observe(&clock, |_, _, cx| cx.notify());
        (clock, subscription)
    }

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            ticks: window.is_visible().then(|| Self::ticks(cx)),
            _visibility: cx.observe_window_visibility(window, |label, visibility, _, cx| {
                label.ticks = visibility.is_visible().then(|| Self::ticks(cx));
                if visibility.is_visible() {
                    cx.notify();
                }
            }),
        }
    }
}

/// Notify the enclosing view once a second while this label remains on screen.
/// The last subscriber releases the clock, cancelling its pending timer.
pub fn tick_while_visible(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) {
    window.use_keyed_state(id, cx, Label::new);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn the_clock_is_shared_and_released_after_the_last_label(cx: &mut gpui::TestAppContext) {
        let first = cx.update(clock);
        let second = cx.update(clock);
        assert_eq!(first.entity_id(), second.entity_id());
        let weak = first.downgrade();
        drop((first, second));
        cx.run_until_parked();
        assert!(weak.upgrade().is_none());
    }

    #[gpui::test]
    fn visible_labels_tick_and_hiding_the_window_releases_the_clock(cx: &mut gpui::TestAppContext) {
        struct Counter(usize);
        impl gpui::Render for Counter {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
                tick_while_visible("counter", window, cx);
                self.0 += 1;
                gpui::div()
            }
        }
        let (counter, cx) = cx.add_window_view(|_, _| Counter(0));
        cx.run_until_parked();
        let initial = cx.update(|_, cx| counter.read(cx).0);
        let weak = cx.update(|_, cx| cx.global::<CurrentClock>().0.clone().unwrap());
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.update(|_, cx| counter.read(cx).0) > initial);
        cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
        cx.run_until_parked();
        assert!(weak.upgrade().is_none());
        cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
        cx.run_until_parked();
        assert!(cx.update(|_, cx| cx.global::<CurrentClock>().0.as_ref().unwrap().upgrade().is_some()));
    }
}
