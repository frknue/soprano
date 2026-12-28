//! Operating system commands the terminal handles itself: the working directory a shell
//! reports (OSC 7 and friends), OSC 52 clipboard reads, which wait for the user, and the
//! program protocols libghostty-vt doesn't know (OSC 7501 status, OSC 7577 resume).

/// The directory a shell reported, as a local path; `None` for another host's directory or
/// an empty report (Ghostty ignores both).
///
/// OSC 7 sends `file://host/path` (percent-encoded), also as `kitty-shell-cwd://`; OSC 9;9
/// and OSC 1337 CurrentDir send a bare path.
pub fn decode_pwd(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let Some(rest) = raw.strip_prefix("file://").or_else(|| raw.strip_prefix("kitty-shell-cwd://")) else {
        return Some(raw.to_owned());
    };
    let slash = rest.find('/')?;
    let (host, path) = (&rest[..slash], &rest[slash..]);
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") && !is_local_host(host) {
        return None;
    }
    let path = percent_decode(path)?;
    // `/C:/Users/...` names `C:\Users\...` on Windows.
    if cfg!(windows) && path.as_bytes().get(2) == Some(&b':') && path.as_bytes()[1].is_ascii_alphabetic() {
        return Some(path[1..].replace('/', "\\"));
    }
    Some(path)
}

fn is_local_host(host: &str) -> bool {
    crate::os::hostname().is_some_and(|name| {
        name.eq_ignore_ascii_case(host)
            // `host.local` (mDNS) and the bare name are the same machine.
            || name.split('.').next().is_some_and(|short| short.eq_ignore_ascii_case(host.split('.').next().unwrap_or(host)))
    })
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A program asked to read the clipboard (`OSC 52 ; <selection> ; ?`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Osc52Read {
    /// The selection letters the program named (`c` when it named none).
    pub selection: String,
}

impl Osc52Read {
    /// Whether the program asked for the selection clipboard (`p` or `s`) rather than the
    /// standard one.
    pub fn wants_selection_clipboard(&self) -> bool {
        matches!(self.selection.chars().next(), Some('p' | 's'))
    }

    /// The answer the program reads: the text base64-encoded, empty when denied.
    pub fn reply(&self, text: &str) -> Vec<u8> {
        use base64::Engine;
        let kind = self.selection.chars().next().unwrap_or('c');
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        format!("\x1b]52;{kind};{encoded}\x1b\\").into_bytes()
    }
}

/// What [`OscScanner`] finds in the program's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScannedOsc {
    ClipboardRead(Osc52Read),
    ProgramStatus(crate::program_status::ProgramStatusMessage),
    /// An OSC 7577 report that verified against the pane's token.
    ProgramResume(crate::program_resume::ProgramResume),
}

/// Finds the OSC sequences libghostty-vt leaves to the host in the program's output, also
/// when one arrives split across reads: OSC 52 read requests (libghostty-vt answers reads only
/// from inside its callback, which can't wait for the user, so reads are answered later by
/// writing the reply to the program), OSC 7501 program status, which it doesn't parse, and
/// OSC 7577 program resume reports, verified against the pane's token (none: ignored).
#[derive(Debug, Default)]
pub struct OscScanner {
    /// The pane's `OSC7577_TOKEN`; without one, resume reports are never collected.
    resume_token: Option<String>,
    state: ScanState,
    body: Vec<u8>,
    /// The body is longer than any sequence looked for, or starts otherwise.
    skipping: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    #[default]
    Ground,
    Escape,
    Osc,
    OscEscape,
}

/// Longer OSC 52 bodies can't be a read request (`52;` + a few selection letters + `;?`).
const MAX_READ_BODY: usize = 32;
/// Maximum retained capacity of `OscScanner::body` across sequences so huge buffers shrink.
const MAX_RETAINED_BODY_CAP: usize = 4096;
const OSC52: &[u8] = b"52;";
const OSC7501: &[u8] = b"7501;";
const OSC7577: &[u8] = b"7577;";

impl OscScanner {
    /// A scanner that accepts OSC 7577 reports signed with `token` (one of the protocol's
    /// form; anything else is no token).
    pub fn with_resume_token(token: Option<&str>) -> Self {
        let resume_token = token.filter(|token| crate::program_resume::valid_token(token)).map(str::to_owned);
        Self { resume_token, ..Self::default() }
    }

    /// Whether OSC 7577 reports can verify here.
    pub fn accepts_resume_reports(&self) -> bool {
        self.resume_token.is_some()
    }

    pub fn scan(&mut self, bytes: &[u8]) -> Vec<ScannedOsc> {
        let mut found = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            match self.state {
                ScanState::Ground => {
                    // Fast-skip plain bytes until the next ESC.
                    if let Some(rel) = bytes[i..].iter().position(|&b| b == 0x1b) {
                        i += rel + 1;
                        self.state = ScanState::Escape;
                    } else {
                        break;
                    }
                }
                ScanState::Escape => {
                    let b = bytes[i];
                    i += 1;
                    self.state = match b {
                        b']' => self.start(),
                        0x1b => ScanState::Escape,
                        _ => ScanState::Ground,
                    };
                }
                ScanState::Osc if self.skipping => {
                    // Fast-skip unwanted or oversized OSC payload until BEL or ESC.
                    if let Some(rel) = bytes[i..].iter().position(|&b| b == 0x07 || b == 0x1b) {
                        let b = bytes[i + rel];
                        i += rel + 1;
                        if b == 0x07 {
                            self.skipping = false;
                            self.state = ScanState::Ground;
                        } else {
                            self.state = ScanState::OscEscape;
                        }
                    } else {
                        break;
                    }
                }
                ScanState::Osc => {
                    let b = bytes[i];
                    i += 1;
                    self.state = match b {
                        0x07 => {
                            found.extend(self.finish());
                            ScanState::Ground
                        }
                        0x1b => ScanState::OscEscape,
                        b => {
                            self.push(b);
                            ScanState::Osc
                        }
                    };
                }
                ScanState::OscEscape => {
                    let b = bytes[i];
                    i += 1;
                    self.state = match b {
                        b'\\' => {
                            found.extend(self.finish());
                            ScanState::Ground
                        }
                        // ESC inside an OSC aborts it and starts a new sequence.
                        b']' => self.start(),
                        0x1b => ScanState::Escape,
                        _ => ScanState::Ground,
                    };
                }
            }
        }
        found
    }

    fn start(&mut self) -> ScanState {
        self.body.clear();
        self.skipping = false;
        ScanState::Osc
    }

    fn push(&mut self, b: u8) {
        if self.skipping {
            return;
        }
        self.body.push(b);
        let wanted = |prefix: &[u8]| {
            let n = self.body.len().min(prefix.len());
            self.body[..n] == prefix[..n]
        };
        let limit = if wanted(OSC52) {
            MAX_READ_BODY
        } else if wanted(OSC7501) {
            crate::program_status::MAX_FRAME
        } else if wanted(OSC7577) && self.resume_token.is_some() {
            crate::program_resume::MAX_BODY
        } else {
            0
        };
        if self.body.len() > limit {
            self.skipping = true;
            self.body.clear();
        }
    }

    fn finish(&mut self) -> Option<ScannedOsc> {
        let skipping = std::mem::take(&mut self.skipping);
        let parsed = if skipping { None } else { Self::parse_body(&self.body, self.resume_token.as_deref()) };
        self.body.clear();
        if self.body.capacity() > MAX_RETAINED_BODY_CAP {
            self.body.shrink_to(MAX_RETAINED_BODY_CAP);
        }
        parsed
    }

    fn parse_body(body: &[u8], resume_token: Option<&str>) -> Option<ScannedOsc> {
        let body = std::str::from_utf8(body).ok()?;
        if let Some(rest) = body.strip_prefix("7501;") {
            return crate::program_status::parse(rest).map(ScannedOsc::ProgramStatus);
        }
        if let Some(rest) = body.strip_prefix("7577;") {
            let token = resume_token?;
            return crate::program_resume::parse(rest, token).map(ScannedOsc::ProgramResume);
        }
        let rest = body.strip_prefix("52;")?;
        let (selection, data) = rest.split_once(';')?;
        if data != "?" || !selection.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        Some(ScannedOsc::ClipboardRead(Osc52Read {
            selection: if selection.is_empty() { "c".into() } else { selection.into() },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc7_file_urls_decode_to_local_paths() {
        assert_eq!(decode_pwd("file:///Users/me/my%20dir").as_deref(), Some("/Users/me/my dir"));
        assert_eq!(decode_pwd("file://localhost/tmp").as_deref(), Some("/tmp"));
        assert_eq!(decode_pwd("kitty-shell-cwd:///tmp/x").as_deref(), Some("/tmp/x"));
        if let Some(host) = crate::os::hostname() {
            assert_eq!(decode_pwd(&format!("file://{host}/srv")).as_deref(), Some("/srv"));
        }
    }

    #[test]
    fn another_hosts_directory_and_empty_reports_are_ignored() {
        assert_eq!(decode_pwd("file://some-remote-box-that-is-not-here/home/x"), None);
        assert_eq!(decode_pwd(""), None);
        assert_eq!(decode_pwd("file:///bad%zz"), None);
    }

    #[test]
    fn bare_paths_pass_through() {
        assert_eq!(decode_pwd("/home/me").as_deref(), Some("/home/me"));
    }

    fn read(selection: &str) -> ScannedOsc {
        ScannedOsc::ClipboardRead(Osc52Read { selection: selection.into() })
    }

    #[test]
    fn osc52_reads_are_found_across_reads_and_writes_are_not() {
        let mut scanner = OscScanner::default();
        assert!(scanner.scan(b"hello \x1b]52;c;aGk=\x07").is_empty());
        assert!(scanner.scan(b"\x1b]52;c").is_empty());
        assert_eq!(scanner.scan(b";?\x1b\\"), vec![read("c")]);
        assert_eq!(scanner.scan(b"\x1b]52;;?\x07"), vec![read("c")]);
        let ScannedOsc::ClipboardRead(found) = scanner.scan(b"\x1b]52;p;?\x07").remove(0) else { panic!() };
        assert!(found.wants_selection_clipboard());
        assert!(scanner.scan(b"\x1b]0;title ;?\x07").is_empty());
    }

    #[test]
    fn program_status_reports_are_found_across_reads() {
        use crate::program_status::{ProgramState, ProgramStatusMessage};
        let mut scanner = OscScanner::default();
        assert!(scanner.scan(b"out \x1b]7501;state=wor").is_empty());
        let found = scanner.scan(b"king:app=omp\x1b\\ more");
        let [ScannedOsc::ProgramStatus(ProgramStatusMessage::Report(status))] = found.as_slice() else {
            panic!("{found:?}")
        };
        assert_eq!((status.state, status.app.as_deref()), (ProgramState::Working, Some("omp")));
        assert_eq!(
            scanner.scan(b"\x1b]7501;?\x07"),
            vec![ScannedOsc::ProgramStatus(ProgramStatusMessage::Query)]
        );
        // A frame over the protocol's limit is dropped whole.
        let long = format!("\x1b]7501;state=done:x={}\x07", "a".repeat(4100));
        assert!(scanner.scan(long.as_bytes()).is_empty());
    }

    #[test]
    fn signed_resume_reports_are_found_across_reads_and_others_are_dropped() {
        use crate::program_resume::ProgramResume;
        use crate::program_resume::tests::{TOKEN, report_body, sequence};
        let argv = ["hermes", "--cli", "--resume", "s1"];
        let seq = sequence(&report_body(12, 1_790_000_000, &argv, Some("/work")), TOKEN);
        let expected = ScannedOsc::ProgramResume(ProgramResume::Report {
            pid: 12,
            time: 1_790_000_000,
            argv: argv.map(str::to_owned).to_vec(),
            cwd: Some("/work".into()),
        });
        let mut scanner = OscScanner::with_resume_token(Some(TOKEN));
        assert!(scanner.accepts_resume_reports());
        // Split anywhere, the ST included.
        for split in [3, 9, seq.len() / 2, seq.len() - 1] {
            assert!(scanner.scan(&seq.as_bytes()[..split]).is_empty(), "{split}");
            assert_eq!(scanner.scan(&seq.as_bytes()[split..]), vec![expected.clone()], "{split}");
        }
        let clear = sequence("pid=12:time=1790000005:clear=1", TOKEN);
        assert_eq!(
            scanner.scan(format!("x{clear}y").as_bytes()),
            vec![ScannedOsc::ProgramResume(ProgramResume::Clear { pid: 12, time: 1_790_000_005 })]
        );
        // Signed with another pane's token.
        assert!(
            scanner
                .scan(sequence(&report_body(12, 1, &argv, None), "another-panes-token-0123456789").as_bytes())
                .is_empty()
        );
        // Longer than the protocol allows: dropped whole, and the scanner recovers.
        let long = sequence(&report_body(12, 1, &["hermes", &"a".repeat(2100)], None), TOKEN);
        assert!(scanner.scan(long.as_bytes()).is_empty());
        assert_eq!(scanner.scan(seq.as_bytes()), vec![expected.clone()]);
        // A pane without a token (or a malformed one) accepts nothing.
        for token in [None, Some("short")] {
            let mut scanner = OscScanner::with_resume_token(token);
            assert!(!scanner.accepts_resume_reports());
            assert!(scanner.scan(seq.as_bytes()).is_empty());
        }
    }

    #[test]
    fn a_read_is_answered_in_base64_with_the_requested_clipboard() {
        let read = Osc52Read { selection: "c".into() };
        assert_eq!(read.reply("hello"), b"\x1b]52;c;aGVsbG8=\x1b\\");
        assert_eq!(read.reply(""), b"\x1b]52;c;\x1b\\");
    }

    #[test]
    fn fast_skip_reuses_body_buffer_and_ignores_utf8_continuation_bytes() {
        let mut scanner = OscScanner::default();
        // UTF-8 prompt glyph `❯` contains 0x9d; it must not enter OSC state.
        let plain = format!("{} \u{276f} plain text", "x".repeat(512));
        assert!(scanner.scan(plain.as_bytes()).is_empty());
        assert_eq!(scanner.scan(b"\x1b]52;c;?\x07"), vec![read("c")]);
        let cap_after_first = scanner.body.capacity();
        assert!(cap_after_first > 0, "body buffer should be retained across sequences");
        assert_eq!(scanner.scan(b"\x1b]52;c;?\x1b\\"), vec![read("c")]);
        assert_eq!(scanner.body.capacity(), cap_after_first);
        // Oversized skipped OSC (ST-terminated and BEL-terminated) recovers cleanly.
        let huge_st = format!("\x1b]0;{}\x1b\\\x1b]52;c;?\x07", "a".repeat(8192));
        assert_eq!(scanner.scan(huge_st.as_bytes()), vec![read("c")]);
        // Aborted skipped OSC (`ESC ]` mid-payload) starts the next OSC cleanly.
        let aborted = format!("\x1b]0;{}\x1b]52;c;?\x07", "b".repeat(128));
        assert_eq!(scanner.scan(aborted.as_bytes()), vec![read("c")]);
    }
}
