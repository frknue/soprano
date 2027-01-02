//! One clock for visible elapsed-time labels. An element subscribes during rendering,
//! so going offscreen or ceasing to display a duration releases its subscription.
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext as _, Context, ElementId, Entity, Global, Subscription, Task, WeakEntity, Window,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TickCadence {
    /// Notify once every second (for sub-minute elapsed durations like `"12s"`).
    Second,
    /// Notify once every minute (for minute/hour/day labels like `"now"`, `"3m"`, `"2h 5m"`).
    Minute,
}

impl TickCadence {
    const fn interval(self) -> Duration {
        match self {
            Self::Second => Duration::from_secs(1),
            Self::Minute => Duration::from_secs(60),
        }
    }
}

struct Clock {
    _timer: Task<()>,
}

#[derive(Default)]
struct CurrentClock(Option<WeakEntity<Clock>>);
impl Global for CurrentClock {}

#[derive(Default)]
struct CurrentMinuteClock(Option<WeakEntity<Clock>>);
impl Global for CurrentMinuteClock {}

#[derive(Default)]
struct CurrentSpinnerClock(Option<WeakEntity<Clock>>);
impl Global for CurrentSpinnerClock {}

struct SpinnerEpoch(Instant);
impl Global for SpinnerEpoch {}

fn spinner_clock(step: Duration, cx: &mut App) -> Entity<Clock> {
    if let Some(clock) = cx.default_global::<CurrentSpinnerClock>().0.as_ref().and_then(WeakEntity::upgrade) {
        return clock;
    }
    let clock = cx.new(|cx: &mut Context<Clock>| Clock {
        _timer: cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(step).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }),
    });
    cx.default_global::<CurrentSpinnerClock>().0 = Some(clock.downgrade());
    clock
}

struct SpinnerLabel {
    step: Duration,
    ticks: Option<(Entity<Clock>, Subscription)>,
    _visibility: Subscription,
    _activation: Subscription,
}

impl SpinnerLabel {
    fn ticks(step: Duration, cx: &mut Context<Self>) -> (Entity<Clock>, Subscription) {
        let clock = spinner_clock(step, cx);
        let subscription = cx.observe(&clock, |_, _, cx| cx.notify());
        (clock, subscription)
    }

    fn should_animate(window: &Window) -> bool {
        window.is_visible() && window.is_window_active()
    }

    fn new(step: Duration, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let active = Self::should_animate(window);
        Self {
            step,
            ticks: active.then(|| Self::ticks(step, cx)),
            _visibility: cx.observe_window_visibility(window, |label, visibility, window, cx| {
                let running = visibility.is_visible() && window.is_window_active();
                label.sync(running, cx);
            }),
            _activation: cx.observe_window_activation(window, |label, window, cx| {
                label.sync(Self::should_animate(window), cx);
            }),
        }
    }

    fn sync(&mut self, running: bool, cx: &mut Context<Self>) {
        if running {
            if self.ticks.is_none() {
                self.ticks = Some(Self::ticks(self.step, cx));
                cx.notify();
            }
        } else if self.ticks.take().is_some() {
            cx.notify();
        }
    }
}

/// Subscribes the enclosing view to one app-wide synchronized spinner clock while `window` is
/// both visible and active, returning the current `[0.0, 1.0)` revolution phase.
///
/// Unlike per-element `with_animation` timers, N spinners across any number of rows share one
/// timer and redraw in lockstep; when the window deactivates or hides, the clock is released
/// immediately and produces zero wakeups or frames.
pub fn tick_spinner_while_active(
    id: impl Into<ElementId>,
    revolution: Duration,
    step: Duration,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let state = window.use_keyed_state(id, cx, |window, cx| SpinnerLabel::new(step, window, cx));
    let running = SpinnerLabel::should_animate(window);
    state.update(cx, |label, cx| {
        label.step = step;
        if running && label.ticks.is_none() {
            label.ticks = Some(SpinnerLabel::ticks(step, cx));
        } else if !running {
            label.ticks = None;
        }
    });
    if !running || revolution.is_zero() {
        return 0.0;
    }
    let now = cx.background_executor().now();
    let epoch = match cx.try_global::<SpinnerEpoch>() {
        Some(epoch) => epoch.0,
        None => {
            cx.set_global(SpinnerEpoch(now));
            now
        }
    };
    let elapsed_nanos = now.saturating_duration_since(epoch).as_nanos();
    let rev_nanos = revolution.as_nanos().max(1);
    (elapsed_nanos % rev_nanos) as f32 / rev_nanos as f32
}

fn clock_for(cadence: TickCadence, cx: &mut App) -> Entity<Clock> {
    let existing = match cadence {
        TickCadence::Second => cx.default_global::<CurrentClock>().0.as_ref().and_then(WeakEntity::upgrade),
        TickCadence::Minute => {
            cx.default_global::<CurrentMinuteClock>().0.as_ref().and_then(WeakEntity::upgrade)
        }
    };
    if let Some(clock) = existing {
        return clock;
    }
    let interval = cadence.interval();
    let clock = cx.new(|cx: &mut Context<Clock>| Clock {
        _timer: cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }),
    });
    match cadence {
        TickCadence::Second => cx.default_global::<CurrentClock>().0 = Some(clock.downgrade()),
        TickCadence::Minute => cx.default_global::<CurrentMinuteClock>().0 = Some(clock.downgrade()),
    }
    clock
}

#[cfg(test)]
fn clock(cx: &mut App) -> Entity<Clock> {
    clock_for(TickCadence::Second, cx)
}

struct Label {
    cadence: TickCadence,
    ticks: Option<(Entity<Clock>, Subscription)>,
    _visibility: Subscription,
}

impl Label {
    fn ticks(cadence: TickCadence, cx: &mut Context<Self>) -> (Entity<Clock>, Subscription) {
        let clock = clock_for(cadence, cx);
        let subscription = cx.observe(&clock, |_, _, cx| cx.notify());
        (clock, subscription)
    }

    fn new(cadence: TickCadence, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            cadence,
            ticks: window.is_visible().then(|| Self::ticks(cadence, cx)),
            _visibility: cx.observe_window_visibility(window, |label, visibility, _, cx| {
                label.ticks = visibility.is_visible().then(|| Self::ticks(label.cadence, cx));
                if visibility.is_visible() {
                    cx.notify();
                }
            }),
        }
    }

    fn set_cadence(&mut self, cadence: TickCadence, window: &Window, cx: &mut Context<Self>) {
        if self.cadence == cadence {
            return;
        }
        self.cadence = cadence;
        self.ticks = window.is_visible().then(|| Self::ticks(cadence, cx));
    }
}

/// Notify the enclosing view once a second while this label remains on screen.
/// The last subscriber releases the clock, cancelling its pending timer.
pub fn tick_while_visible(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) {
    tick_with_cadence(id, TickCadence::Second, window, cx);
}

/// Notify the enclosing view once a minute while this label remains on screen.
/// The last subscriber releases the clock, cancelling its pending timer.
pub fn tick_every_minute_while_visible(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) {
    tick_with_cadence(id, TickCadence::Minute, window, cx);
}

/// Notify the enclosing view on `cadence` while this label remains on screen, switching
/// seamlessly between second- and minute-granularity shared clocks without leaking timers.
pub fn tick_with_cadence(id: impl Into<ElementId>, cadence: TickCadence, window: &mut Window, cx: &mut App) {
    let state = window.use_keyed_state(id, cx, |window, cx| Label::new(cadence, window, cx));
    state.update(cx, |label, cx| label.set_cadence(cadence, window, cx));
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

    #[gpui::test]
    fn minute_cadence_skips_one_second_ticks_and_switching_cadence_releases_the_unused_clock(
        cx: &mut gpui::TestAppContext,
    ) {
        struct LabelView {
            cadence: TickCadence,
            renders: usize,
        }
        impl gpui::Render for LabelView {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
                tick_with_cadence("cadence-label", self.cadence, window, cx);
                self.renders += 1;
                gpui::div()
            }
        }

        let (view, cx) = cx.add_window_view(|_, _| LabelView { cadence: TickCadence::Minute, renders: 0 });
        cx.run_until_parked();
        let initial = cx.update(|_, cx| view.read(cx).renders);
        let minute_clock = cx.update(|_, cx| {
            assert!(
                cx.try_global::<CurrentClock>()
                    .and_then(|g| g.0.as_ref())
                    .and_then(WeakEntity::upgrade)
                    .is_none(),
                "minute cadence should not create the 1s clock"
            );
            cx.global::<CurrentMinuteClock>().0.clone().expect("minute clock created")
        });
        assert!(minute_clock.upgrade().is_some());

        // Minute cadence does NOT tick at 1s.
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| view.read(cx).renders), initial);

        // Minute cadence DOES tick at 60s.
        cx.executor().advance_clock(Duration::from_secs(59));
        cx.run_until_parked();
        let after_minute = cx.update(|_, cx| view.read(cx).renders);
        assert!(after_minute > initial, "minute cadence should tick after 60s");

        // Switching Minute -> Second releases the minute clock and creates the 1s clock.
        view.update(cx, |v, cx| {
            v.cadence = TickCadence::Second;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(minute_clock.upgrade().is_none(), "switching to Second should release the minute clock");
        let second_clock = cx.update(|_, cx| cx.global::<CurrentClock>().0.clone().expect("second clock"));
        assert!(second_clock.upgrade().is_some());

        // Second cadence ticks at 1s.
        let before_sec = cx.update(|_, cx| view.read(cx).renders);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.update(|_, cx| view.read(cx).renders) > before_sec);

        // Switching Second -> Minute releases the 1s clock and restores the minute clock.
        view.update(cx, |v, cx| {
            v.cadence = TickCadence::Minute;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(second_clock.upgrade().is_none(), "switching to Minute should release the 1s clock");
        assert!(cx.update(|_, cx| {
            cx.global::<CurrentMinuteClock>().0.as_ref().and_then(WeakEntity::upgrade).is_some()
        }));
    }

    #[gpui::test]
    fn spinner_clock_is_shared_and_releases_when_window_deactivates_or_hides(cx: &mut gpui::TestAppContext) {
        struct TwoSpinners {
            renders: usize,
            last_phase: f32,
        }
        impl gpui::Render for TwoSpinners {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
                let first = tick_spinner_while_active(
                    "spinner-1",
                    Duration::from_millis(900),
                    Duration::from_millis(100),
                    window,
                    cx,
                );
                let second = tick_spinner_while_active(
                    "spinner-2",
                    Duration::from_millis(900),
                    Duration::from_millis(100),
                    window,
                    cx,
                );
                assert!((first - second).abs() < f32::EPSILON);
                self.last_phase = first;
                self.renders += 1;
                gpui::div()
            }
        }
        let (view, cx) = cx.add_window_view(|_, _| TwoSpinners { renders: 0, last_phase: 0.0 });
        cx.run_until_parked();
        // Inactive window starts with no spinner clock.
        assert!(cx.update(|_, cx| {
            cx.try_global::<CurrentSpinnerClock>()
                .and_then(|g| g.0.as_ref())
                .and_then(WeakEntity::upgrade)
                .is_none()
        }));

        // Activating the window creates one shared spinner clock that ticks every step.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let initial = cx.update(|_, cx| view.read(cx).renders);
        let weak = cx.update(|_, cx| cx.global::<CurrentSpinnerClock>().0.clone().expect("spinner clock"));
        assert!(weak.upgrade().is_some());

        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(cx.update(|_, cx| view.read(cx).renders) > initial);

        // Deactivating releases the spinner clock immediately.
        cx.deactivate_window();
        cx.run_until_parked();
        assert!(weak.upgrade().is_none(), "deactivating window should release the spinner clock");

        // Re-activating recreates it, and hiding also releases it.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let weak2 = cx.update(|_, cx| cx.global::<CurrentSpinnerClock>().0.clone().expect("spinner clock"));
        assert!(weak2.upgrade().is_some());

        cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
        cx.run_until_parked();
        assert!(weak2.upgrade().is_none(), "hiding window should release the spinner clock");

        cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
        cx.run_until_parked();
        assert!(cx.update(|_, cx| {
            cx.global::<CurrentSpinnerClock>().0.as_ref().and_then(WeakEntity::upgrade).is_some()
        }));
    }
}
