//! Voice input for the chat's and the dashboard's composer: a microphone that turns into Stop
//! while it records, a level meter, and the transcript handed to the composer.
//!
//! Recording and transcribing happen in the `SopranoDictation` helper beside the app's
//! executable (`native/dictation`, macOS 26 and later), one process per recording, with Apple's
//! on-device speech model. Without the helper there is no microphone button.

use std::collections::VecDeque;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, Context, EventEmitter, IntoElement, Pixels, Render, Styled, Task, Window, div, prelude::*,
};
use soprano_ui::status::StatusGlyph;
use soprano_ui::{ActiveSopranoTheme, IconName, SopranoTheme, icon};

/// Bars in the level meter, one per level the helper reports.
const METER_BARS: usize = 18;
/// Silence is not a failure: its note goes away by itself, sooner than an error.
const NOTHING_HEARD_SHOWS: Duration = Duration::from_millis(2500);
const ERROR_SHOWS: Duration = Duration::from_secs(12);

/// What the helper reports while it records and transcribes.
#[derive(Clone, Debug, PartialEq)]
pub enum RecorderEvent {
    Recording,
    /// How loud it is, 0 to 1.
    Level(f32),
    /// The speech model of one of the person's languages is missing and downloads now.
    Downloading,
    /// The speech models are there.
    Ready,
    Text(String),
    Failed(String),
}

impl RecorderEvent {
    /// Reads one line of the helper's output; `None` for events that change nothing here.
    fn parse(line: &str) -> Option<Self> {
        let line: serde_json::Value = serde_json::from_str(line).ok()?;
        let text = || line["value"].as_str().unwrap_or_default().to_owned();
        Some(match line["event"].as_str()? {
            "recording" => Self::Recording,
            "level" => Self::Level(line["value"].as_f64()? as f32),
            "downloading" => Self::Downloading,
            "ready" => Self::Ready,
            "text" => Self::Text(text()),
            "error" => Self::Failed(text()),
            _ => return None,
        })
    }
}

/// A recording in progress. Dropping it discards the recording.
pub trait Recorder {
    /// Ends the recording; its transcript follows as [`RecorderEvent::Text`].
    fn finish(&mut self);
}

/// Starts a recording: its events and its handle.
pub type StartRecording =
    Rc<dyn Fn() -> io::Result<(async_channel::Receiver<RecorderEvent>, Box<dyn Recorder>)>>;

/// The helper's end of a recording: it stops on a line, and discards everything once this closes.
struct HelperRecorder(ChildStdin);

impl Recorder for HelperRecorder {
    fn finish(&mut self) {
        // A helper that is gone already said why on its output.
        let _ = self.0.write_all(b"stop\n");
    }
}

/// The voice input helper of this app, where there is one and the system can run it.
fn helper() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let helper = match std::env::var_os("SOPRANO_DICTATION_HELPER").map(PathBuf::from) {
        Some(path) if path.is_absolute() => path,
        _ => std::env::current_exe().ok()?.with_file_name("SopranoDictation"),
    };
    let version = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").ok()?;
    (helper.is_file() && runs_helper(&version)).then_some(helper)
}

/// Whether the `SystemVersion.plist` is of macOS 26 or later. An app built with an older SDK
/// reads 26 as 16, a version that never existed otherwise.
fn runs_helper(system_version: &str) -> bool {
    system_version
        .split_once("<key>ProductVersion</key>")
        .and_then(|(_, rest)| rest.split_once("<string>"))
        .and_then(|(_, version)| version.split(['.', '<']).next()?.trim().parse::<u32>().ok())
        .is_some_and(|major| major >= 16)
}

fn start_helper(helper: &Path) -> io::Result<(async_channel::Receiver<RecorderEvent>, Box<dyn Recorder>)> {
    let mut child = Command::new(helper)
        .arg("record")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(io::Error::other("the voice input helper has no pipes"));
    };
    let (events, received) = async_channel::unbounded();
    std::thread::Builder::new().name("dictation".into()).spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(event) = RecorderEvent::parse(&line) {
                let _ = events.try_send(event);
            }
        }
        let _ = child.wait();
    })?;
    Ok((received, Box::new(HelperRecorder(stdin))))
}

/// What the composer does about its voice input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DictationEvent {
    /// Recording was asked for: the editor takes the keyboard, so Escape and Return reach it.
    Started,
    /// The transcript goes in at the caret. `send` when Return was pressed meanwhile; it holds
    /// whether that was the alternate send (steer).
    Transcript { text: String, send: Option<bool> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Idle,
    /// The helper starts, and the first time macOS asks for the microphone.
    Starting,
    Recording,
    Transcribing,
    Failed(String),
}

pub struct Dictation {
    start: Option<StartRecording>,
    pub(crate) phase: Phase,
    downloading: bool,
    send: Option<bool>,
    levels: VecDeque<f32>,
    recorder: Option<Box<dyn Recorder>>,
    /// Follows the recording, or clears the failure after a while.
    task: Option<Task<()>>,
    enabled: bool,
    compact: bool,
    /// Sized with the chat's zoom, else the app's.
    chat_zoomed: bool,
}

impl EventEmitter<DictationEvent> for Dictation {}

impl Dictation {
    pub fn new(chat_zoomed: bool) -> Self {
        let start = helper().map(|helper| -> StartRecording { Rc::new(move || start_helper(&helper)) });
        Self {
            start,
            phase: Phase::Idle,
            downloading: false,
            send: None,
            levels: VecDeque::new(),
            recorder: None,
            task: None,
            enabled: true,
            compact: false,
            chat_zoomed,
        }
    }

    /// Records with `start` instead of the app's helper (tests and demos).
    pub fn set_recorder(&mut self, start: StartRecording, cx: &mut Context<Self>) {
        self.cancel(cx);
        self.start = Some(start);
        cx.notify();
    }

    /// Whether this computer has voice input at all.
    pub fn is_available(&self) -> bool {
        self.start.is_some()
    }

    /// Whether a recording runs or its transcript is on its way.
    pub fn is_active(&self) -> bool {
        matches!(self.phase, Phase::Starting | Phase::Recording | Phase::Transcribing)
    }

    /// Why there is no transcript, for the composer's error line.
    pub fn error(&self) -> Option<&str> {
        match &self.phase {
            Phase::Failed(message) => Some(message),
            _ => None,
        }
    }

    /// Whether the composer takes text, and whether it is too narrow for the level meter.
    pub fn set_layout(&mut self, enabled: bool, compact: bool) {
        self.enabled = enabled;
        self.compact = compact;
    }

    pub fn start(&mut self, cx: &mut Context<Self>) {
        let Some(start) = self.start.clone().filter(|_| self.enabled && !self.is_active()) else { return };
        self.levels.clear();
        self.downloading = false;
        self.send = None;
        match start() {
            Ok((events, recorder)) => {
                self.phase = Phase::Starting;
                self.recorder = Some(recorder);
                self.task = Some(cx.spawn(async move |this, cx| {
                    while let Ok(event) = events.recv().await {
                        if this.update(cx, |this, cx| this.apply(event, cx)).is_err() {
                            return;
                        }
                    }
                    // Gone without a transcript or a reason.
                    let _ = this.update(cx, |this, cx| {
                        if this.is_active() {
                            this.fail("Voice input stopped unexpectedly.", ERROR_SHOWS, cx);
                        }
                    });
                }));
                cx.emit(DictationEvent::Started);
            }
            Err(error) => self.fail(&format!("Voice input could not start: {error}"), ERROR_SHOWS, cx),
        }
        cx.notify();
    }

    /// Ends the recording and transcribes it, sending the message afterwards with `send`.
    pub fn finish(&mut self, send: Option<bool>, cx: &mut Context<Self>) {
        if !self.is_active() {
            return;
        }
        self.send = send.or(self.send);
        match self.phase {
            Phase::Recording => {
                self.phase = Phase::Transcribing;
                if let Some(recorder) = self.recorder.as_mut() {
                    recorder.finish();
                }
            }
            // Nothing was recorded yet that could be sent.
            Phase::Starting => {
                self.cancel(cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Discards the recording or its transcript. Returns whether there was one.
    pub fn cancel(&mut self, cx: &mut Context<Self>) -> bool {
        let active = self.is_active();
        self.recorder = None;
        self.task = None;
        if self.phase != Phase::Idle {
            self.phase = Phase::Idle;
            cx.notify();
        }
        active
    }

    fn apply(&mut self, event: RecorderEvent, cx: &mut Context<Self>) {
        match event {
            RecorderEvent::Recording if self.phase == Phase::Starting => self.phase = Phase::Recording,
            RecorderEvent::Level(level) if self.phase == Phase::Recording => {
                if self.levels.len() == METER_BARS {
                    self.levels.pop_front();
                }
                self.levels.push_back(level.clamp(0.0, 1.0));
            }
            RecorderEvent::Recording | RecorderEvent::Level(_) => return,
            RecorderEvent::Downloading => self.downloading = true,
            RecorderEvent::Ready => self.downloading = false,
            RecorderEvent::Text(text) if text.trim().is_empty() => {
                self.fail("No speech heard", NOTHING_HEARD_SHOWS, cx);
            }
            RecorderEvent::Text(text) => {
                self.phase = Phase::Idle;
                self.recorder = None;
                let send = self.send.take();
                cx.emit(DictationEvent::Transcript { text: text.trim().to_owned(), send });
            }
            RecorderEvent::Failed(message) => self.fail(&message, ERROR_SHOWS, cx),
        }
        cx.notify();
    }

    fn fail(&mut self, message: &str, shows: Duration, cx: &mut Context<Self>) {
        self.phase = Phase::Failed(message.to_owned());
        self.recorder = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(shows).await;
            let _ = this.update(cx, |this, cx| this.cancel(cx));
        }));
        cx.notify();
    }

    fn tooltip(&self) -> String {
        match &self.phase {
            Phase::Idle => "Start voice input".into(),
            Phase::Starting => "Starting…".into(),
            Phase::Recording => "Stop voice input (Return sends, Esc discards)".into(),
            Phase::Transcribing if self.downloading => "Downloading the speech model…".into(),
            Phase::Transcribing => "Transcribing…".into(),
            Phase::Failed(message) => message.clone(),
        }
    }

    /// The last levels as bars, the newest at the right.
    fn render_meter(&self, scale: impl Fn(f32) -> Pixels, t: &SopranoTheme) -> AnyElement {
        let quiet = METER_BARS - self.levels.len();
        let levels = std::iter::repeat_n(0.0, quiet).chain(self.levels.iter().copied());
        let color = t.foreground.opacity(if self.phase == Phase::Recording { 0.75 } else { 0.35 });
        div()
            .debug_selector(|| "composer-dictation-meter".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(scale(2.0))
            .h(scale(20.0))
            .children(
                levels
                    .map(|level| {
                        div().w(scale(2.0)).h(scale(2.0 + 16.0 * level)).rounded(scale(1.0)).bg(color)
                    })
                    .collect::<Vec<_>>(),
            )
            .into_any_element()
    }
}

impl Render for Dictation {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.soprano_theme().clone();
        let zoom = if self.chat_zoomed { t.chat_zoom_factor() } else { 1.0 };
        let theme = t.clone();
        let chat_zoomed = self.chat_zoomed;
        let scale = move |v: f32| if chat_zoomed { theme.cz(v) } else { theme.z(v) };
        let shows_meter = !self.compact && matches!(self.phase, Phase::Recording | Phase::Transcribing);
        let clickable = match self.phase {
            Phase::Idle | Phase::Failed(_) => self.enabled,
            Phase::Recording => true,
            Phase::Starting | Phase::Transcribing => false,
        };
        let glyph = match self.phase {
            Phase::Idle | Phase::Failed(_) => {
                icon(IconName::Mic).size(15.0 * zoom).color(t.muted).into_any_element()
            }
            Phase::Recording => div().size(scale(9.0)).rounded(scale(2.0)).bg(t.failed).into_any_element(),
            Phase::Starting | Phase::Transcribing => StatusGlyph::spinner().color(t.muted).into_any_element(),
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(scale(6.0))
            .when(shows_meter, |row| row.child(self.render_meter(scale.clone(), &t)))
            .child(
                div()
                    .id("composer-dictation")
                    .debug_selector(|| "composer-dictation".into())
                    .size(scale(28.0))
                    .rounded(scale(8.0))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .tooltip(soprano_ui::tooltip(self.tooltip()))
                    .when(clickable, |button| {
                        button.cursor_pointer().hover(|s| s.bg(t.hover)).on_click(cx.listener(
                            |this, _, _, cx| {
                                if this.phase == Phase::Recording {
                                    this.finish(None, cx);
                                } else {
                                    this.start(cx);
                                }
                            },
                        ))
                    })
                    .when(!self.enabled && !self.is_active(), |button| button.opacity(0.45))
                    .child(glyph),
            )
    }
}

/// `dictated` as it goes into `text` in place of `range`: apart from the words around it.
pub fn spaced_transcript(text: &str, range: &Range<usize>, dictated: &str) -> String {
    let before = text.get(..range.start).and_then(|t| t.chars().next_back());
    let after = text.get(range.end..).and_then(|t| t.chars().next());
    let lead = if before.is_some_and(|c| !c.is_whitespace()) { " " } else { "" };
    let trail = if after.is_some_and(char::is_alphanumeric) { " " } else { "" };
    format!("{lead}{dictated}{trail}")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A recorder driven by the test: the events it sends, and what was asked of it.
    #[derive(Default)]
    pub(crate) struct FakeRecorder {
        pub events: RefCell<Option<async_channel::Sender<RecorderEvent>>>,
        pub log: Rc<RefCell<Vec<&'static str>>>,
    }

    struct FakeHandle(Rc<RefCell<Vec<&'static str>>>);

    impl Recorder for FakeHandle {
        fn finish(&mut self) {
            self.0.borrow_mut().push("finish");
        }
    }

    impl Drop for FakeHandle {
        fn drop(&mut self) {
            self.0.borrow_mut().push("drop");
        }
    }

    impl FakeRecorder {
        pub fn start(self: &Rc<Self>) -> StartRecording {
            let this = self.clone();
            Rc::new(move || {
                let (sender, receiver) = async_channel::unbounded();
                *this.events.borrow_mut() = Some(sender);
                this.log.borrow_mut().push("start");
                Ok((receiver, Box::new(FakeHandle(this.log.clone())) as Box<dyn Recorder>))
            })
        }

        pub fn send(&self, event: RecorderEvent) {
            self.events.borrow().as_ref().expect("a recording").try_send(event).expect("listening");
        }
    }

    #[test]
    fn the_helpers_lines_become_events() {
        let parse = RecorderEvent::parse;
        assert_eq!(parse(r#"{"event":"recording"}"#), Some(RecorderEvent::Recording));
        assert_eq!(parse(r#"{"value":0.5,"event":"level"}"#), Some(RecorderEvent::Level(0.5)));
        assert_eq!(parse(r#"{"event":"text","value":"Grüße"}"#), Some(RecorderEvent::Text("Grüße".into())));
        assert_eq!(
            parse(r#"{"event":"error","code":"failed","value":"No."}"#),
            Some(RecorderEvent::Failed("No.".into()))
        );
        assert_eq!(parse(r#"{"event":"transcribing"}"#), None);
        assert_eq!(parse("noise"), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_helper_records_until_it_is_told_to_stop_and_ends_when_dropped() {
        use std::os::unix::fs::PermissionsExt as _;
        let folder = tempfile::tempdir().expect("folder");
        let helper = folder.path().join("helper");
        let left = folder.path().join("left");
        let script = format!(
            "#!/bin/sh\necho '{{\"event\":\"recording\"}}'\nread line\necho \"{{\\\"event\\\":\\\"text\\\",\\\"value\\\":\\\"$1 $line\\\"}}\"\nread line\ntouch '{}'\n",
            left.display()
        );
        std::fs::write(&helper, script).expect("script");
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).expect("executable");

        let (events, mut recorder) = start_helper(&helper).expect("started");
        assert_eq!(events.recv_blocking(), Ok(RecorderEvent::Recording));
        recorder.finish();
        assert_eq!(events.recv_blocking(), Ok(RecorderEvent::Text("record stop".into())));
        assert!(!left.exists(), "it waits while the recorder is kept");
        drop(recorder);
        assert!(events.recv_blocking().is_err(), "its output ends");
        assert!(left.exists());
    }

    #[test]
    fn the_helper_runs_on_macos_26_and_later() {
        let plist = |v: &str| format!("<key>ProductVersion</key>\n\t<string>{v}</string>");
        assert!(runs_helper(&plist("27.3")) && runs_helper(&plist("26.0")) && runs_helper(&plist("16.0")));
        assert!(!runs_helper(&plist("15.6.1")) && !runs_helper(""));
    }

    #[test]
    fn a_transcript_keeps_apart_from_the_words_around_it() {
        assert_eq!(spaced_transcript("", &(0..0), "Hello."), "Hello.");
        assert_eq!(spaced_transcript("Fix", &(3..3), "this"), " this");
        assert_eq!(spaced_transcript("Fix it", &(4..4), "all of"), "all of ");
        assert_eq!(spaced_transcript("Fix old.", &(4..7), "new"), "new");
    }
}
