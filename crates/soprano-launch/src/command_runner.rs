//! Runs the agent CLIs (`claude`, `codex`, `omp`) the way agent panes start them — through
//! the user's interactive login shell, so PATH and environment match — and plain executables
//! (`Accounts/CommandRunner.swift`). Synchronous: call it from a worker thread.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;

use crate::quote::{ShellFlavor, powershell_quoted, shell_quoted};

/// Output of a finished command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandResult {
    /// Exit status; the signal number for a command killed by a signal, -1 when unknown.
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CommandResult {
    pub fn succeeded(&self) -> bool {
        self.status == 0
    }

    /// The last non-empty stderr line, else stdout's: what a CLI says when it fails. Lines end
    /// at any newline character, a bare `\r` included (Swift's `isNewline`), so a spinner's
    /// progress does not stay in the message.
    pub fn failure_message(&self) -> String {
        for stream in [&self.stderr, &self.stdout] {
            let text = stripping_terminal_codes(stream);
            if let Some(last) =
                text.split(is_newline).map(|l| l.trim_matches([' ', '\t'])).rfind(|l| !l.is_empty())
            {
                return last.to_owned();
            }
        }
        format!("exited with status {}", self.status)
    }

    /// [`failure_message`](Self::failure_message), except that `env`'s "not found" (status
    /// 127) names the missing CLI instead.
    pub fn failure_message_running(&self, command: &str) -> String {
        if self.status == 127 {
            format!("{command} is not installed or not on the login shell's PATH.")
        } else {
            self.failure_message()
        }
    }
}

/// Why a command produced no result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandError {
    LaunchFailed(String),
    /// Stopped at its timeout; carries what it had printed until then.
    TimedOut {
        stdout: String,
        stderr: String,
    },
    Cancelled,
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LaunchFailed(reason) => write!(f, "Could not start the command: {reason}"),
            Self::TimedOut { .. } => f.write_str("The command took too long and was stopped."),
            Self::Cancelled => f.write_str("Cancelled."),
        }
    }
}

impl std::error::Error for CommandError {}

/// Cancels a running command from another thread. The command and everything it started
/// get SIGTERM, then SIGKILL after 3 s (its process group on Unix; `taskkill /T` on Windows).
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Sends interactive input from another thread into a running command's stdin.
#[derive(Clone, Debug, Default)]
pub struct StdinChannel {
    sender: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>>,
}

impl StdinChannel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes `bytes` to the running command's stdin. Returns whether the pipe is still open.
    pub fn send(&self, bytes: impl Into<Vec<u8>>) -> bool {
        let sender = self.sender.lock().unwrap_or_else(|p| p.into_inner()).clone();
        sender.is_some_and(|tx| tx.send(bytes.into()).is_ok())
    }

    /// Closes the command's stdin pipe (EOF).
    pub fn close(&self) {
        self.sender.lock().unwrap_or_else(|p| p.into_inner()).take();
    }

    fn attach(&self) -> mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        *self.sender.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
        rx
    }
}

/// Called with each complete output line (stdout and stderr), on a reader thread.
pub type LineHandler = Arc<dyn Fn(&str) + Send + Sync>;

/// Options for one run.
#[derive(Clone)]
pub struct RunOptions {
    pub timeout: Duration,
    /// Replaces the whole environment when set; otherwise the app's is inherited.
    pub environment: Option<BTreeMap<String, String>>,
    /// The command's working folder; the app's when unset.
    pub working_directory: Option<PathBuf>,
    /// Sends stderr into the same pipe as stdout, so `stdout` holds both in the order they
    /// were written and `stderr` stays empty.
    pub merge_stderr: bool,
    /// Written to stdin, which is then closed (unless `keep_stdin_open`).
    pub input: Option<Vec<u8>>,
    /// Leaves stdin open until the command ends, for CLIs that treat end-of-input as
    /// "cancel".
    pub keep_stdin_open: bool,
    /// Keeps stdin open and forwards chunks sent through this channel as they arrive.
    pub stdin_channel: Option<StdinChannel>,
    pub on_output_line: Option<LineHandler>,
    pub cancel: Option<CancelToken>,
}

impl RunOptions {
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            timeout,
            environment: None,
            working_directory: None,
            merge_stderr: false,
            input: None,
            keep_stdin_open: false,
            stdin_channel: None,
            on_output_line: None,
            cancel: None,
        }
    }
}

/// Runs commands for the accounts and automations layers.
#[derive(Clone, Debug)]
pub struct CommandRunner {
    /// The login shell agent panes use.
    pub shell: String,
}

impl Default for CommandRunner {
    fn default() -> Self {
        Self { shell: soprano_platform::shell::user_shell() }
    }
}

/// Marks where the rc files' output ends and the command's begins on stderr (ASCII record
/// separator): prompt themes complain on stderr when there is no terminal, and that must not
/// pass for the command's error.
pub const COMMAND_START_MARKER: char = '\u{1E}';

impl CommandRunner {
    pub fn new(shell: impl Into<String>) -> Self {
        Self { shell: shell.into() }
    }

    /// The `-lic` script (or PowerShell `-Command` script) [`run_cli`](Self::run_cli) runs.
    /// `overrides` are applied with `exec env` *after* the rc files ran, so a profile that
    /// exports, say, `CODEX_HOME` cannot redirect a managed login.
    pub fn cli_arguments(&self, arguments: &[String], overrides: &BTreeMap<String, String>) -> Vec<String> {
        match ShellFlavor::of(&self.shell) {
            ShellFlavor::Posix => {
                let words: Vec<String> = overrides
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .chain(arguments.iter().cloned())
                    .map(|w| shell_quoted(&w))
                    .collect();
                vec!["-lic".into(), format!("printf '\\036' >&2; exec env {}", words.join(" "))]
            }
            ShellFlavor::PowerShell => {
                let mut script = vec!["[Console]::Error.Write([char]0x1E)".to_owned()];
                script.extend(overrides.iter().map(|(k, v)| format!("$env:{k} = {}", powershell_quoted(v))));
                if let Some(program) = arguments.first() {
                    script.push(powershell_missing_command_check(program));
                }
                let words: Vec<String> = arguments.iter().map(|a| powershell_quoted(a)).collect();
                script.push(format!("& {}", words.join(" ")));
                script.push("exit $LASTEXITCODE".into());
                vec!["-NoLogo".into(), "-Command".into(), script.join("; ")]
            }
        }
    }

    /// Runs `arguments` through the login shell in Soprano's environment minus its pane
    /// variables (see [`background_environment`]) and returns stderr from the marker on.
    /// `options.environment` is ignored: the child inherits the app's environment byte for
    /// byte, so a variable that is not valid UTF-8 passes through untouched.
    pub fn run_cli(
        &self,
        arguments: &[String],
        overrides: &BTreeMap<String, String>,
        mut options: RunOptions,
    ) -> Result<CommandResult, CommandError> {
        options.environment = None;
        let removed: Vec<std::ffi::OsString> =
            std::env::vars_os().map(|(k, _)| k).filter(|k| is_pane_variable(&k.to_string_lossy())).collect();
        let result = run_process(&self.shell, &self.cli_arguments(arguments, overrides), options, &removed)?;
        match result.stderr.rfind(COMMAND_START_MARKER) {
            Some(index) => Ok(CommandResult {
                stderr: result.stderr[index + COMMAND_START_MARKER.len_utf8()..].to_owned(),
                ..result
            }),
            None => Ok(result),
        }
    }

    /// Runs `executable` directly.
    pub fn run(
        &self,
        executable: &str,
        arguments: &[String],
        options: RunOptions,
    ) -> Result<CommandResult, CommandError> {
        run_process(executable, arguments, options, &[])
    }
}

/// PowerShell has no `env` to exit 127 when the CLI is missing (`& 'x'` leaves
/// `$LASTEXITCODE` unset, so `exit $LASTEXITCODE` exits 0); check first, so
/// [`CommandResult::failure_message_running`] can name the missing CLI.
pub(crate) fn powershell_missing_command_check(program: &str) -> String {
    let quoted = powershell_quoted(program);
    format!(
        "if (-not (Get-Command -ErrorAction SilentlyContinue {quoted})) {{ \
         [Console]::Error.WriteLine({}); exit 127 }}",
        powershell_quoted(&format!("{program}: command not found"))
    )
}

fn is_pane_variable(key: &str) -> bool {
    key.starts_with("SOPRANO_") || key == "TERM_PROGRAM"
}

/// Swift's `Character.isNewline`.
fn is_newline(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// Soprano's own environment minus its pane variables: a background login must not report
/// agent events or look like it runs inside a pane.
pub fn background_environment(env: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, String> {
    env.into_iter().filter(|(k, _)| !is_pane_variable(k)).collect()
}

static TERMINAL_CODES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\x1B(\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1B]*(\x07|\x1B\\)|[@-Z\\-_])").expect("valid regex")
});
static HTTPS_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https://[^\s"'<>]+"#).expect("valid regex"));

/// Removes ANSI escape sequences (colors, cursor moves) from CLI output.
pub fn stripping_terminal_codes(text: &str) -> String {
    TERMINAL_CODES.replace_all(text, "").into_owned()
}

/// The first `https://` URL in a line of CLI output, when it is a well-formed URL (what
/// Swift's `URL(string:)` accepted: a host, an optional numeric port, and only RFC 3986
/// characters or valid percent escapes).
pub fn first_url(line: &str) -> Option<String> {
    let text = stripping_terminal_codes(line);
    let found = HTTPS_URL.find(&text)?.as_str();
    is_well_formed_https_url(found).then(|| found.to_owned())
}

fn is_well_formed_https_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let bytes = rest.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        let allowed = b.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=%".contains(&b);
        if !allowed {
            return false;
        }
        if b == b'%'
            && !(bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit))
        {
            return false;
        }
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, port) = if let Some(after) = host_port.strip_prefix('[') {
        match after.split_once(']') {
            Some((ip, tail)) if !ip.is_empty() => (ip, tail.strip_prefix(':').unwrap_or(tail)),
            _ => return false,
        }
    } else {
        host_port.split_once(':').unwrap_or((host_port, ""))
    };
    !host.is_empty() && !host.contains(['[', ']']) && port.bytes().all(|b| b.is_ascii_digit())
}

fn run_process(
    executable: &str,
    arguments: &[String],
    options: RunOptions,
    removed_environment: &[std::ffi::OsString],
) -> Result<CommandResult, CommandError> {
    if options.cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
        return Err(CommandError::Cancelled);
    }
    let mut command = Command::new(executable);
    command.args(arguments);
    if let Some(environment) = &options.environment {
        command.env_clear().envs(environment);
    }
    for key in removed_environment {
        command.env_remove(key);
    }
    if let Some(directory) = &options.working_directory {
        command.current_dir(directory);
    }
    hide_console(&mut command);
    lead_own_group(&mut command);
    let wants_stdin = options.input.is_some() || options.keep_stdin_open || options.stdin_channel.is_some();
    command.stdin(if wants_stdin { Stdio::piped() } else { Stdio::null() });
    let merged = if options.merge_stderr {
        let (reader, writer) = std::io::pipe().map_err(|e| CommandError::LaunchFailed(e.to_string()))?;
        let error_writer = writer.try_clone().map_err(|e| CommandError::LaunchFailed(e.to_string()))?;
        command.stdout(writer).stderr(error_writer);
        Some(reader)
    } else {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        None
    };
    let spawned = command.spawn();
    // The command holds our copies of a merged pipe's write end; they must close for the
    // read to end with the command.
    drop(command);
    let mut child = spawned.map_err(|e| CommandError::LaunchFailed(e.to_string()))?;

    let stdout = Arc::new(Mutex::new(Vec::new()));
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let (closed_tx, closed_rx) = mpsc::channel::<()>();
    let mut open = 0;
    if let Some(reader) = merged {
        spawn_reader(reader, stdout.clone(), options.on_output_line.clone(), closed_tx.clone());
        open += 1;
    }
    if let Some(pipe) = child.stdout.take() {
        spawn_reader(pipe, stdout.clone(), options.on_output_line.clone(), closed_tx.clone());
        open += 1;
    }
    if let Some(pipe) = child.stderr.take() {
        spawn_reader(pipe, stderr.clone(), options.on_output_line.clone(), closed_tx.clone());
        open += 1;
    }
    drop(closed_tx);

    let mut stdin = child.stdin.take();
    if let Some(channel) = &options.stdin_channel {
        let rx = channel.attach();
        let initial = options.input.clone();
        if let Some(mut pipe) = stdin.take() {
            thread::spawn(move || {
                if let Some(bytes) = initial
                    && (pipe.write_all(&bytes).is_err() || pipe.flush().is_err())
                {
                    return;
                }
                while let Ok(bytes) = rx.recv() {
                    if pipe.write_all(&bytes).is_err() || pipe.flush().is_err() {
                        break;
                    }
                }
            });
        }
    } else if let Some(input) = options.input.clone() {
        // Large input would block until the command reads it; write from the side. With
        // `keep_stdin_open` a second handle writes and the original stays open until exit.
        let writer: Option<Box<dyn Write + Send>> = if options.keep_stdin_open {
            stdin
                .as_ref()
                .and_then(|pipe| pipe.try_clone_handle())
                .map(|f| Box::new(f) as Box<dyn Write + Send>)
        } else {
            stdin.take().map(|pipe| Box::new(pipe) as Box<dyn Write + Send>)
        };
        if let Some(mut writer) = writer {
            thread::spawn(move || {
                let _ = writer.write_all(&input);
            });
        }
    }

    let deadline = Instant::now() + options.timeout;
    let mut timed_out = false;
    let mut cancelled = false;
    let mut kill_at: Option<Instant> = None;
    let mut poll_delay = Duration::from_millis(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        let now = Instant::now();
        if !(cancelled || timed_out) {
            if options.cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
                cancelled = true;
            } else if now >= deadline {
                timed_out = true;
            }
            if cancelled || timed_out {
                terminate(&mut child);
                kill_at = Some(now + Duration::from_secs(3));
                poll_delay = Duration::from_millis(1);
            }
        }
        // SIGTERM, then SIGKILL for a command that ignores it.
        if kill_at.is_some_and(|at| now >= at) {
            kill(&mut child);
            kill_at = None;
            poll_delay = Duration::from_millis(1);
        }
        thread::sleep(poll_delay);
        poll_delay = (poll_delay * 2).min(Duration::from_millis(10));
    };
    drop(stdin);
    if let Some(channel) = &options.stdin_channel {
        channel.close();
    }
    if let Some(at) = kill_at {
        // The command ended on SIGTERM; what it started may ignore it.
        finish_stopping(&child, at);
    }

    // A child the command spawned (a browser opener, say) can hold the pipes open after the
    // command itself exited; don't wait for it longer than half a second.
    let grace = Instant::now() + Duration::from_millis(500);
    while open > 0 {
        let left = grace.saturating_duration_since(Instant::now());
        match closed_rx.recv_timeout(left) {
            Ok(()) => open -= 1,
            Err(_) => break,
        }
    }

    let text = |buffer: &Arc<Mutex<Vec<u8>>>| {
        String::from_utf8_lossy(&buffer.lock().map(|b| b.clone()).unwrap_or_default()).into_owned()
    };
    if cancelled {
        return Err(CommandError::Cancelled);
    }
    if timed_out {
        return Err(CommandError::TimedOut { stdout: text(&stdout), stderr: text(&stderr) });
    }
    Ok(CommandResult {
        status: status.map(exit_code).unwrap_or(-1),
        stdout: text(&stdout),
        stderr: text(&stderr),
    })
}

fn spawn_reader(
    mut pipe: impl Read + Send + 'static,
    sink: Arc<Mutex<Vec<u8>>>,
    on_line: Option<LineHandler>,
    closed: mpsc::Sender<()>,
) {
    thread::spawn(move || {
        let mut partial: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut sink) = sink.lock() {
                        sink.extend_from_slice(&chunk[..n]);
                    }
                    partial.extend_from_slice(&chunk[..n]);
                    while let Some(newline) = partial.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = partial.drain(..=newline).collect();
                        if let Some(handler) = &on_line {
                            handler(&String::from_utf8_lossy(&line[..line.len() - 1]));
                        }
                    }
                }
            }
        }
        if !partial.is_empty()
            && let Some(handler) = &on_line
        {
            handler(&String::from_utf8_lossy(&partial));
        }
        let _ = closed.send(());
    });
}

/// A second handle on the child's stdin, so input is written on another thread while the
/// original stays open for `keep_stdin_open`.
trait CloneHandle {
    fn try_clone_handle(&self) -> Option<std::fs::File>;
}

impl CloneHandle for std::process::ChildStdin {
    fn try_clone_handle(&self) -> Option<std::fs::File> {
        #[cfg(unix)]
        {
            use std::os::fd::AsFd;
            self.as_fd().try_clone_to_owned().ok().map(std::fs::File::from)
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsHandle;
            self.as_handle().try_clone_to_owned().ok().map(std::fs::File::from)
        }
    }
}

/// The command leads its own process group, so whatever it starts is in it too.
#[cfg(unix)]
fn lead_own_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(not(unix))]
fn lead_own_group(_command: &mut Command) {}

#[cfg(unix)]
fn signal_group(child: &Child, signal: i32) -> bool {
    match i32::try_from(child.id()) {
        // SAFETY: kill(2) on the process group our own child leads.
        Ok(pid) => unsafe { libc::kill(-pid, signal) == 0 },
        Err(_) => false,
    }
}

#[cfg(unix)]
fn terminate(child: &mut Child) {
    signal_group(child, libc::SIGTERM);
}

#[cfg(unix)]
fn kill(child: &mut Child) {
    signal_group(child, libc::SIGKILL);
}

/// After the command exited: give the rest of its group until `kill_at` to end on SIGTERM,
/// then SIGKILL whatever is left.
#[cfg(unix)]
fn finish_stopping(child: &Child, kill_at: Instant) {
    while Instant::now() < kill_at {
        // Signal 0 only checks whether the group still has members.
        if !signal_group(child, 0) {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    signal_group(child, libc::SIGKILL);
}

#[cfg(not(unix))]
fn terminate(child: &mut Child) {
    // Windows has no SIGTERM. End the shell and everything it started (`taskkill /T`):
    // killing only the shell leaves, say, `codex login` holding its callback port, and the
    // next sign-in fails.
    let mut taskkill = Command::new("taskkill");
    taskkill
        .args(["/T", "/F", "/PID", &child.id().to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_console(&mut taskkill);
    let _ = taskkill.status();
    let _ = child.kill();
}

#[cfg(not(unix))]
fn kill(child: &mut Child) {
    let _ = child.kill();
}

/// `taskkill /T` already ended the whole tree.
#[cfg(not(unix))]
fn finish_stopping(_child: &Child, _kill_at: Instant) {}

/// Background commands get no console window on Windows.
#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_command: &mut Command) {}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return signal;
        }
    }
    -1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_messages_prefer_the_last_stderr_line_without_colors() {
        let result = CommandResult {
            status: 1,
            stdout: "out\n".into(),
            stderr: "noise\n\x1b[31mboom\x1b[0m\n\n".into(),
        };
        assert_eq!(result.failure_message(), "boom");
        let quiet = CommandResult { status: 2, stdout: String::new(), stderr: String::new() };
        assert_eq!(quiet.failure_message(), "exited with status 2");
        let missing = CommandResult { status: 127, ..quiet };
        assert_eq!(
            missing.failure_message_running("codex"),
            "codex is not installed or not on the login shell's PATH."
        );
    }

    #[test]
    fn a_bare_carriage_return_ends_a_line_of_the_failure_message() {
        let result =
            CommandResult { status: 1, stdout: String::new(), stderr: "50%\r100% failed: x\r\n".into() };
        assert_eq!(result.failure_message(), "100% failed: x");
        let separated =
            CommandResult { status: 1, stdout: "a\u{2028}b  \u{0B}".into(), stderr: String::new() };
        assert_eq!(separated.failure_message(), "b");
    }

    #[test]
    fn the_first_https_url_is_found_behind_terminal_codes() {
        assert_eq!(
            first_url("Open \x1b]8;;x\x07\x1b[1mhttps://auth.example.com/a?b=1\x1b[0m to log in").as_deref(),
            Some("https://auth.example.com/a?b=1")
        );
        assert_eq!(first_url("no link"), None);
    }

    #[test]
    fn malformed_urls_are_not_offered() {
        assert_eq!(first_url("go to https:// now"), None);
        assert_eq!(first_url("https://host:port/x"), None);
        assert_eq!(first_url("https://a.com/{x}"), None);
        assert_eq!(first_url("https://a.com/%zz"), None);
        assert_eq!(first_url("https://[::1]:8080/cb").as_deref(), Some("https://[::1]:8080/cb"));
        assert_eq!(first_url("https://u@a.com:443/p%20q#f").as_deref(), Some("https://u@a.com:443/p%20q#f"));
    }

    #[test]
    fn powershell_reports_a_missing_cli_as_status_127() {
        let arguments =
            CommandRunner::new("pwsh.exe").cli_arguments(&["codex".into(), "login".into()], &BTreeMap::new());
        assert_eq!(
            arguments,
            vec![
                "-NoLogo".to_owned(),
                "-Command".into(),
                "[Console]::Error.Write([char]0x1E); if (-not (Get-Command -ErrorAction SilentlyContinue 'codex')) \
                 { [Console]::Error.WriteLine('codex: command not found'); exit 127 }; & 'codex' 'login'; \
                 exit $LASTEXITCODE"
                    .into(),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_run_passes_non_utf8_variables_through_and_drops_pane_variables() {
        use std::os::unix::ffi::OsStrExt;
        // SAFETY: test-only variables no other test reads.
        unsafe {
            std::env::set_var("LAUNCH_TEST_LATIN1", std::ffi::OsStr::from_bytes(b"caf\xe9"));
            std::env::set_var("SOPRANO_TEST_PANE_MARKER", "x");
        }
        let script =
            "printf %s \"$LAUNCH_TEST_LATIN1\" | od -An -tx1; echo \"${SOPRANO_TEST_PANE_MARKER-unset}\"";
        let result = CommandRunner::new("/bin/sh")
            .run_cli(
                &["sh".into(), "-c".into(), script.into()],
                &BTreeMap::new(),
                RunOptions::with_timeout(Duration::from_secs(10)),
            )
            .expect("ran");
        let words: Vec<&str> = result.stdout.split_whitespace().collect();
        assert_eq!(words, ["63", "61", "66", "e9", "unset"]);
    }

    #[test]
    fn overrides_are_applied_after_the_rc_files_with_exec_env() {
        let runner = CommandRunner::new("/bin/zsh");
        let overrides = BTreeMap::from([("CODEX_HOME".to_owned(), "/a b".to_owned())]);
        assert_eq!(
            runner.cli_arguments(&["codex".into(), "login".into()], &overrides),
            vec!["-lic".to_owned(), "printf '\\036' >&2; exec env 'CODEX_HOME=/a b' 'codex' 'login'".into()]
        );
    }

    #[test]
    fn background_logins_carry_no_pane_identity() {
        let env = background_environment([
            ("SOPRANO_PANE_ID".to_owned(), "p".to_owned()),
            ("TERM_PROGRAM".into(), "Soprano".into()),
            ("PATH".into(), "/bin".into()),
        ]);
        assert_eq!(env, BTreeMap::from([("PATH".to_owned(), "/bin".to_owned())]));
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_run_drops_what_the_rc_files_printed_on_stderr() {
        let runner = CommandRunner::new("/bin/sh");
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let collected = lines.clone();
        let mut options = RunOptions::with_timeout(Duration::from_secs(10));
        options.on_output_line =
            Some(Arc::new(move |line: &str| collected.lock().unwrap().push(line.to_owned())));
        let overrides = BTreeMap::from([("GREETING".to_owned(), "hi there".to_owned())]);
        let script = "echo \"$GREETING\"; echo oops >&2; exit 3".to_owned();
        let result = runner.run_cli(&["sh".into(), "-c".into(), script], &overrides, options).expect("ran");
        assert_eq!(result.status, 3);
        assert_eq!(result.stdout, "hi there\n");
        assert_eq!(result.stderr, "oops\n");
        assert!(lines.lock().unwrap().contains(&"hi there".to_owned()));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_takes_too_long_is_stopped() {
        let started = Instant::now();
        let error = CommandRunner::default()
            .run("/bin/sleep", &["5".into()], RunOptions::with_timeout(Duration::from_millis(200)))
            .expect_err("timed out");
        assert_eq!(error, CommandError::TimedOut { stdout: String::new(), stderr: String::new() });
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn a_timed_out_command_keeps_its_output_and_takes_everything_it_started_with_it() {
        let directory = tempfile::tempdir().expect("tempdir");
        // A background child that ignores SIGTERM, so only the group's SIGKILL ends it.
        let script = "(trap '' TERM; sleep 30) & echo $! > pid; echo partial; echo oops >&2; sleep 30";
        let mut options = RunOptions::with_timeout(Duration::from_millis(300));
        options.working_directory = Some(directory.path().to_path_buf());
        let error = CommandRunner::default()
            .run("/bin/sh", &["-c".into(), script.into()], options)
            .expect_err("timed out");
        assert_eq!(error, CommandError::TimedOut { stdout: "partial\n".into(), stderr: "oops\n".into() });

        let pid: i32 = std::fs::read_to_string(directory.path().join("pid"))
            .expect("pid written in the working directory")
            .trim()
            .parse()
            .expect("pid");
        let gone = (0..100).any(|_| {
            // SAFETY: signal 0 only checks whether the process exists.
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            if alive {
                thread::sleep(Duration::from_millis(20));
            }
            !alive
        });
        assert!(gone, "the background child outlived the timeout");
    }

    #[cfg(unix)]
    #[test]
    fn merged_output_keeps_the_order_it_was_written_in() {
        let mut options = RunOptions::with_timeout(Duration::from_secs(10));
        options.merge_stderr = true;
        let result = CommandRunner::default()
            .run("/bin/sh", &["-c".into(), "echo one; echo two >&2; echo three".into()], options)
            .expect("ran");
        assert_eq!(result.stdout, "one\ntwo\nthree\n");
        assert_eq!(result.stderr, "");
    }

    #[cfg(unix)]
    #[test]
    fn input_is_written_to_stdin_and_a_cancelled_command_reports_it() {
        let mut options = RunOptions::with_timeout(Duration::from_secs(10));
        options.input = Some(b"piped\n".to_vec());
        let result = CommandRunner::default().run("/bin/cat", &[], options).expect("ran");
        assert_eq!(result.stdout, "piped\n");

        let token = CancelToken::new();
        let mut options = RunOptions::with_timeout(Duration::from_secs(10));
        options.cancel = Some(token.clone());
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            token.cancel();
        });
        let error =
            CommandRunner::default().run("/bin/sleep", &["5".into()], options).expect_err("cancelled");
        canceller.join().expect("joined");
        assert_eq!(error, CommandError::Cancelled);
    }

    #[cfg(unix)]
    #[test]
    fn stdin_channel_sends_interactive_input_after_the_command_prompts() {
        let channel = StdinChannel::new();
        let sender = channel.clone();
        let mut options = RunOptions::with_timeout(Duration::from_secs(10));
        options.stdin_channel = Some(channel);
        options.on_output_line = Some(Arc::new(move |line: &str| {
            if line.contains("READY") {
                assert!(sender.send(b"auth-code-42\n"));
            }
        }));
        let result = CommandRunner::default()
            .run("/bin/sh", &["-c".into(), "echo READY; read code; echo GOT:$code".into()], options)
            .expect("ran");
        assert!(result.succeeded());
        assert_eq!(result.stdout, "READY\nGOT:auth-code-42\n");
    }

    #[test]
    fn a_missing_executable_fails_to_launch() {
        let error = CommandRunner::default()
            .run("/definitely/not/here", &[], RunOptions::with_timeout(Duration::from_secs(1)))
            .expect_err("missing");
        assert!(matches!(error, CommandError::LaunchFailed(_)));
    }
}
