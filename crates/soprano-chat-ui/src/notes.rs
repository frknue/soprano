//! What a message refers to, without GPUI: quoted text of the conversation and lines of a
//! file or diff, each with an optional comment. The composer shows them as cards; in the
//! message they are Markdown before the text, which every agent and the timeline read alike.

use std::path::Path;

use soprano_editor::{LineComment, lines_label};

/// Longer selections are cut in the message: the agent has the file.
const MAX_CODE_LINES: usize = 60;

/// What a note refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteSubject {
    /// Text selected in the conversation.
    Quote(String),
    /// Lines of a file or diff ([`LineComment::comment`] is the note's own).
    Lines(LineComment),
}

/// One card over the composer's editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerNote {
    pub subject: NoteSubject,
    pub comment: String,
}

impl ComposerNote {
    pub fn quote(text: impl Into<String>) -> Self {
        Self { subject: NoteSubject::Quote(text.into().trim().to_owned()), comment: String::new() }
    }

    pub fn lines(mut lines: LineComment) -> Self {
        let comment = std::mem::take(&mut lines.comment);
        Self { subject: NoteSubject::Lines(lines), comment }
    }

    /// The card's one line about the subject.
    pub fn title(&self) -> String {
        match &self.subject {
            NoteSubject::Quote(text) => text.split_whitespace().collect::<Vec<_>>().join(" "),
            NoteSubject::Lines(lines) => lines.title(),
        }
    }

    /// The whole subject, for the card's tooltip.
    pub fn subject_text(&self) -> String {
        match &self.subject {
            NoteSubject::Quote(text) => text.clone(),
            NoteSubject::Lines(lines) => lines.path.to_string_lossy().into_owned(),
        }
    }

    /// The note as Markdown; paths inside `cwd` are relative to it.
    fn markdown(&self, cwd: &Path) -> String {
        let subject = match &self.subject {
            NoteSubject::Quote(text) => quoted(text),
            NoteSubject::Lines(lines) => lines_markdown(lines, cwd),
        };
        match self.comment.trim() {
            "" => subject,
            comment => format!("{subject}\n\n{comment}"),
        }
    }
}

/// `text` as a Markdown block quote.
pub fn quoted(text: &str) -> String {
    text.trim()
        .lines()
        .map(|line| if line.trim().is_empty() { ">".to_owned() } else { format!("> {line}") })
        .collect::<Vec<_>>()
        .join("\n")
}

fn lines_markdown(lines: &LineComment, cwd: &Path) -> String {
    let path = lines.path.strip_prefix(cwd).unwrap_or(&lines.path).to_string_lossy().into_owned();
    let one = lines.lines.start() == lines.lines.end();
    let version = if lines.before_change { " (before the change)" } else { "" };
    let noun = if one { "line" } else { "lines" };
    let all: Vec<&str> = lines.code.lines().collect();
    let mut code = all[..all.len().min(MAX_CODE_LINES)].join("\n");
    if all.len() > MAX_CODE_LINES {
        code.push_str(&format!("\n… {} more lines", all.len() - MAX_CODE_LINES));
    }
    let fence = fence_for(&code);
    let language = if lines.is_diff {
        "diff"
    } else {
        lines.path.extension().and_then(|extension| extension.to_str()).unwrap_or_default()
    };
    format!("`{path}` {noun} {}{version}:\n{fence}{language}\n{code}\n{fence}", lines_label(&lines.lines))
}

/// A code fence longer than any run of backticks in `code`.
fn fence_for(code: &str) -> String {
    let longest = code
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    "`".repeat(longest.max(2) + 1)
}

/// The notes, then the text typed with them, as one message text.
pub fn with_notes(notes: &[ComposerNote], text: &str, cwd: &Path) -> String {
    notes
        .iter()
        .map(|note| note.markdown(cwd))
        .chain(std::iter::once(text.trim().to_owned()))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(code: &str, is_diff: bool) -> LineComment {
        LineComment {
            path: "/work/repo/src/main.rs".into(),
            lines: 12..=13,
            before_change: false,
            code: code.into(),
            is_diff,
            comment: "Rename this".into(),
        }
    }

    #[test]
    fn a_message_has_its_quotes_and_comments_before_the_text() {
        let mut quote = ComposerNote::quote("First line\n\nSecond line\n");
        quote.comment = "Why?".into();
        let notes = [quote, ComposerNote::lines(lines("-old\n+new", true))];
        assert_eq!(
            with_notes(&notes, " And the tests? ", Path::new("/work/repo")),
            "> First line\n>\n> Second line\n\nWhy?\n\n\
             `src/main.rs` lines 12–13:\n```diff\n-old\n+new\n```\n\nRename this\n\n\
             And the tests?"
        );
        assert_eq!(with_notes(&[], " Hi ", Path::new("/")), "Hi");
        assert_eq!(with_notes(&[ComposerNote::quote("A")], "", Path::new("/")), "> A");
    }

    #[test]
    fn lines_outside_the_folder_keep_their_whole_path_and_name_their_language() {
        let text = with_notes(&[ComposerNote::lines(lines("let a = 1;", false))], "", Path::new("/other"));
        assert!(text.starts_with("`/work/repo/src/main.rs` lines 12–13:\n```rs\nlet a = 1;\n```"), "{text}");
    }

    #[test]
    fn code_with_fences_gets_a_longer_fence_and_long_code_is_cut() {
        let text = with_notes(&[ComposerNote::lines(lines("```sh\nls\n```", false))], "", Path::new("/"));
        assert!(text.contains("````rs\n```sh\nls\n```\n````"), "{text}");
        let long = vec!["x"; 100].join("\n");
        let text = with_notes(&[ComposerNote::lines(lines(&long, false))], "", Path::new("/"));
        assert!(text.contains("\n… 40 more lines\n```"), "{text}");
    }
}
