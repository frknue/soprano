//! The Program Resume Protocol (OSC 7577, revision 0.5): a program tells the terminal the
//! command that brings it back (`hermes --cli --resume <id>`), authenticated with the pane's
//! secret, so the terminal can restore it after a restart. Only the parser and verifier live
//! here; what a report means for a pane is the host's business.
//!
//! A report is `ESC ] 7577 ; pid=<pid>:time=<unix>:argv=<b64>,<b64>,…[:cwd=<b64>]:mac=<hex> ST`;
//! a clear is `pid=<pid>:time=<unix>:clear=1:mac=<hex>`. `mac` is the lowercase hex SHA-256
//! of `<everything before ":mac=">:<token>`, where the token is the pane's `OSC7577_TOKEN`.

use base64::Engine as _;
use sha2::{Digest, Sha256};

/// The environment variable that hands a pane's program its secret.
pub const TOKEN_VAR: &str = "OSC7577_TOKEN";
/// The longest complete sequence: `ESC ] 7577 ;`, the body and the two-byte ST.
pub const MAX_SEQUENCE: usize = 2048;
/// `ESC ]` plus the two-byte ST around an OSC body.
const FRAMING: usize = 4;
const PREFIX: &str = "7577;";
const MAX_ARGV: usize = 64;
const MAC_HEX: usize = 64;

/// The longest OSC body (`7577;` included) a valid sequence can carry.
pub const MAX_BODY: usize = MAX_SEQUENCE - FRAMING;

/// An authenticated OSC 7577 report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramResume {
    /// The command that resumes the program reporting it (`pid`), as of `time` (Unix seconds).
    Report { pid: u32, time: u64, argv: Vec<String>, cwd: Option<String> },
    /// `pid` withdrew its command (the user ended it).
    Clear { pid: u32, time: u64 },
}

impl ProgramResume {
    /// When the program sent it (Unix seconds).
    pub fn time(&self) -> u64 {
        match self {
            Self::Report { time, .. } | Self::Clear { time, .. } => *time,
        }
    }
}

/// Whether `token` has the protocol's form (`[A-Za-z0-9_-]{22,64}`).
pub fn valid_token(token: &str) -> bool {
    (22..=64).contains(&token.len())
        && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Parses and verifies the body of an OSC 7577 sequence after its `7577;` prefix against the
/// pane's `token`. `None` for anything the protocol says to ignore: a bad or missing `mac`,
/// a malformed field, an over-long sequence.
pub fn parse(body: &str, token: &str) -> Option<ProgramResume> {
    if !valid_token(token) || PREFIX.len() + body.len() > MAX_BODY {
        return None;
    }
    let (signed, mac) = body.rsplit_once(":mac=")?;
    if mac.len() != MAC_HEX || !mac.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let expected = hex(&Sha256::digest(format!("{signed}:{token}").as_bytes()));
    if !constant_time_eq(expected.as_bytes(), mac.as_bytes()) {
        return None;
    }

    let mut pid = None;
    let mut time = None;
    let mut argv = None;
    let mut cwd = None;
    let mut clear = None;
    for pair in signed.split(':') {
        let (key, value) = pair.split_once('=')?;
        let slot = match key {
            "pid" => &mut pid,
            "time" => &mut time,
            "argv" => &mut argv,
            "cwd" => &mut cwd,
            "clear" => &mut clear,
            // Later revisions may add fields; the mac covers them.
            _ => continue,
        };
        // A field given twice is ambiguous.
        if slot.replace(value).is_some() {
            return None;
        }
    }
    let pid = positive(pid?).and_then(|pid| u32::try_from(pid).ok())?;
    let time = positive(time?)?;
    match (clear, argv) {
        (Some("1"), None) if cwd.is_none() => Some(ProgramResume::Clear { pid, time }),
        (None, Some(argv)) => {
            let argv = argv.split(',').map(decode_text).collect::<Option<Vec<_>>>()?;
            if argv.len() > MAX_ARGV || !valid_argv0(&argv[0]) {
                return None;
            }
            let cwd = match cwd {
                Some(cwd) => Some(decode_text(cwd).filter(|cwd| valid_abs_path(cwd))?),
                None => None,
            };
            Some(ProgramResume::Report { pid, time, argv, cwd })
        }
        _ => None,
    }
}

/// A decimal number of at least 1, digits only.
fn positive(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse::<u64>().ok().filter(|n| *n >= 1)
}

/// Standard padded base64 decoding to UTF-8 without C0, DEL or C1 controls.
fn decode_text(value: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(value).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

/// An absolute path: a POSIX root, a drive letter and separator, or a UNC path.
fn valid_abs_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with("\\\\")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

/// `argv[0]`: an absolute path, or a bare command name that isn't an option.
fn valid_argv0(arg: &str) -> bool {
    !arg.is_empty() && (valid_abs_path(arg) || (!arg.contains(['/', '\\']) && !arg.starts_with('-')))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Compares without stopping at the first difference, so timing tells nothing about the mac.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const TOKEN: &str = "s3cr3t-pane-token_0123456789abcdef";

    /// Builds a sequence the way Hermes' encoder (`terminal_notify._finalize_osc7577`) does.
    pub(crate) fn sequence(body: &str, token: &str) -> String {
        let mac = hex(&Sha256::digest(format!("{body}:{token}").as_bytes()));
        format!("\x1b]7577;{body}:mac={mac}\x1b\\")
    }

    pub(crate) fn report_body(pid: u32, time: u64, argv: &[&str], cwd: Option<&str>) -> String {
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let argv = argv.iter().map(|a| b64(a)).collect::<Vec<_>>().join(",");
        let mut body = format!("pid={pid}:time={time}:argv={argv}");
        if let Some(cwd) = cwd {
            body.push_str(&format!(":cwd={}", b64(cwd)));
        }
        body
    }

    fn parsed(seq: &str, token: &str) -> Option<ProgramResume> {
        let body = seq.strip_prefix("\x1b]7577;")?.strip_suffix("\x1b\\")?;
        parse(body, token)
    }

    #[test]
    fn a_signed_report_yields_its_command_and_directory() {
        let argv = ["/Users/me/.local/bin/hermes", "-p", "default", "--cli", "--resume", "20260101_abc"];
        let seq = sequence(&report_body(4242, 1_790_000_000, &argv, Some("/Users/me/repo")), TOKEN);
        assert_eq!(
            parsed(&seq, TOKEN),
            Some(ProgramResume::Report {
                pid: 4242,
                time: 1_790_000_000,
                argv: argv.map(str::to_owned).to_vec(),
                cwd: Some("/Users/me/repo".into()),
            })
        );
        // Empty arguments and Windows directories are fine.
        let seq = sequence(&report_body(7, 9, &["hermes", "", "x"], Some(r"C:\Users\me")), TOKEN);
        assert!(matches!(parsed(&seq, TOKEN), Some(ProgramResume::Report { cwd: Some(_), .. })));
    }

    #[test]
    fn a_clear_names_the_program_that_withdrew_its_command() {
        let seq = sequence("pid=4242:time=1790000001:clear=1", TOKEN);
        assert_eq!(parsed(&seq, TOKEN), Some(ProgramResume::Clear { pid: 4242, time: 1_790_000_001 }));
        // A clear carries no command.
        let both = sequence(&format!("{}:clear=1", report_body(1, 1, &["hermes"], None)), TOKEN);
        assert_eq!(parsed(&both, TOKEN), None);
        assert_eq!(parsed(&sequence("pid=1:time=1:clear=0", TOKEN), TOKEN), None);
    }

    #[test]
    fn a_report_signed_with_another_token_or_tampered_with_is_ignored() {
        let body = report_body(1, 2, &["hermes", "--resume", "a"], None);
        let seq = sequence(&body, "another-panes-token-0123456789");
        assert_eq!(parsed(&seq, TOKEN), None);
        let tampered = sequence(&body, TOKEN).replace("pid=1:", "pid=2:");
        assert_eq!(parsed(&tampered, TOKEN), None);
        // Uppercase or short macs, a missing mac, a malformed token.
        let good = sequence(&body, TOKEN);
        assert_eq!(parsed(&good.to_uppercase(), TOKEN), None);
        assert_eq!(parse(&body, TOKEN), None);
        assert_eq!(parse(&format!("{body}:mac=abc"), TOKEN), None);
        assert_eq!(parsed(&sequence(&body, "short"), "short"), None);
        assert!(parsed(&good, TOKEN).is_some());
    }

    #[test]
    fn malformed_fields_reject_the_whole_report() {
        let bad = |body: &str| parsed(&sequence(body, TOKEN), TOKEN);
        let hermes = base64::engine::general_purpose::STANDARD.encode("hermes");
        assert_eq!(bad(&format!("pid=0:time=1:argv={hermes}")), None);
        assert_eq!(bad(&format!("pid=+1:time=1:argv={hermes}")), None);
        assert_eq!(bad(&format!("pid=1:time=0:argv={hermes}")), None);
        assert_eq!(bad(&format!("pid=99999999999:time=1:argv={hermes}")), None);
        assert_eq!(bad(&format!("time=1:argv={hermes}")), None);
        assert_eq!(bad(&format!("pid=1:pid=2:time=1:argv={hermes}")), None);
        // Unpadded or non-base64 arguments.
        assert_eq!(bad("pid=1:time=1:argv=aGVybWVz,YQ"), None);
        assert_eq!(bad("pid=1:time=1:argv=!!!!"), None);
        assert_eq!(bad(&report_body(1, 1, &["hermes", "a\u{1b}b"], None)), None);
        assert_eq!(bad(&report_body(1, 1, &["hermes", "a\u{85}b"], None)), None);
        assert_eq!(bad(&report_body(1, 1, &["bin/hermes"], None)), None);
        assert_eq!(bad(&report_body(1, 1, &["--resume"], None)), None);
        assert_eq!(bad(&report_body(1, 1, &[""], None)), None);
        assert_eq!(bad(&report_body(1, 1, &["hermes"], Some("relative/dir"))), None);
        assert_eq!(bad(&report_body(1, 1, &["hermes"], Some("/tmp/\nx"))), None);
        let many = vec!["a"; 65];
        assert_eq!(bad(&report_body(1, 1, &many, None)), None);
        assert!(bad(&report_body(1, 1, &many[..64], None)).is_some());
        // Unknown fields are covered by the mac and skipped.
        assert!(bad(&format!("pid=1:time=1:argv={hermes}:future=x")).is_some());
    }

    #[test]
    fn a_sequence_over_2048_bytes_is_rejected() {
        let fits = |len: usize| {
            let mut argv = vec!["hermes".to_owned()];
            let body = report_body(1, 1, &["hermes"], None);
            let base = sequence(&body, TOKEN).len();
            // Each extra `,<b64 of n bytes>` costs 1 + 4n/3 bytes; pad to the length asked for.
            let room = len - base - 1;
            argv.push("a".repeat(room / 4 * 3));
            let seq = sequence(
                &report_body(1, 1, &argv.iter().map(String::as_str).collect::<Vec<_>>(), None),
                TOKEN,
            );
            (seq.len(), parsed(&seq, TOKEN).is_some())
        };
        let (len, ok) = fits(MAX_SEQUENCE);
        assert!(len <= MAX_SEQUENCE && ok, "{len}");
        let (len, ok) = fits(MAX_SEQUENCE + 8);
        assert!(len > MAX_SEQUENCE && !ok, "{len}");
    }
}
