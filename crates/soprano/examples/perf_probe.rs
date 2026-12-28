use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, Bounds, Context, Entity, Render, StyleRefinement, Styled, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, size,
};
use soprano_explorer::FilesPanel;
use soprano_platform::StateStore;
use soprano_ui::fonts::UI_FONT_FAMILY;
use soprano_ui::theme::AppearancePreference;
use soprano_ui::{ActiveSopranoTheme, SopranoAssets};

#[cfg(target_os = "linux")]
fn thread_cpu_ms() -> f64 {
    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }
    unsafe extern "C" {
        fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
    }
    let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe {
        clock_gettime(3 /* CLOCK_THREAD_CPUTIME_ID */, &mut ts);
    }
    ts.tv_sec as f64 * 1000.0 + ts.tv_nsec as f64 / 1_000_000.0
}

#[cfg(not(target_os = "linux"))]
fn thread_cpu_ms() -> f64 {
    0.0
}

struct Probe {
    files: Entity<FilesPanel>,
    cached: bool,
    frames: usize,
    wall0: Instant,
    cpu0: f64,
    last: Instant,
    dts: Vec<f64>,
}

impl Probe {
    fn new(cached: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        eprintln!("gpu_specs: {:?}", window.gpu_specs());
        let cwd = std::env::current_dir().unwrap().to_string_lossy().into_owned();
        let files = cx.new(|cx| FilesPanel::new(StateStore::in_memory(), window, cx));
        files.update(cx, |f, cx| {
            f.set_working_directory(Some(&cwd), cx);
            f.set_active(true, cx);
        });
        let now = Instant::now();
        Self { files, cached, frames: 0, wall0: now, cpu0: 0.0, last: now, dts: Vec::new() }
    }
}

impl Render for Probe {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64() * 1000.0;
        self.last = now;
        if self.frames == 20 {
            self.wall0 = now;
            self.cpu0 = thread_cpu_ms();
        } else if self.frames > 20 && self.frames <= 140 {
            self.dts.push(dt);
        }
        self.frames += 1;
        if self.frames <= 140 {
            window.request_animation_frame();
        } else if self.frames == 141 {
            let wall_ms = self.wall0.elapsed().as_secs_f64() * 1000.0;
            let cpu_ms = thread_cpu_ms() - self.cpu0;
            let mut sorted = self.dts.clone();
            sorted.sort_by(|a, b| a.total_cmp(b));
            let avg = sorted.iter().sum::<f64>() / sorted.len() as f64;
            let p50 = sorted[sorted.len() / 2];
            let p95 = sorted[(sorted.len() * 95) / 100];
            let max = *sorted.last().unwrap();
            eprintln!(
                "120 steady frames (cached={}): wall={wall_ms:.1}ms cpu={cpu_ms:.1}ms ({:.2}ms CPU/frame, {:.1}% CPU) | dt avg={avg:.2}ms p50={p50:.2}ms p95={p95:.2}ms max={max:.2}ms",
                self.cached,
                cpu_ms / 120.0,
                100.0 * cpu_ms / wall_ms,
            );
            cx.spawn(async move |_, cx| {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        }
        let t = cx.soprano_theme().clone();
        t.apply_to_window(window);
        let child = if self.cached {
            let mut style = StyleRefinement::default();
            style.size.width = Some(t.z(322.).into());
            style.size.height = Some(gpui::relative(1.0).into());
            self.files.clone().cached(style).into_any_element()
        } else {
            div().w(t.z(322.)).h_full().child(self.files.clone()).into_any_element()
        };
        div().size_full().bg(t.canvas).font_family(UI_FONT_FAMILY).child(child)
    }
}

fn main() {
    let cached = std::env::args().any(|a| a == "--cached");
    gpui_platform::application()
        .with_assets(SopranoAssets::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../resources")))
        .run(move |cx: &mut App| {
            soprano_ui::init(cx, "folio", AppearancePreference::System);
            let bounds = Bounds::centered(None, size(px(1433.), px(926.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    inactive_frame_interval: None,
                    ..Default::default()
                },
                |window, cx| {
                    let probe = cx.new(|cx| Probe::new(cached, window, cx));
                    cx.new(|cx| gpui_component::Root::new(probe, window, cx))
                },
            )
            .expect("window opens");
            cx.activate(true);
        });
}
