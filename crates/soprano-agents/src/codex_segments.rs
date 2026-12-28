//! The files one Codex thread is written to.
//!
//! A thread starts in `rollout-<time>-<thread id>.jsonl`. Going back to an earlier message
//! leaves that file as it is and continues in `rollout-<time>-<thread id>_<segment id>.jsonl`,
//! whose header names the part of the earlier file that still counts (`history_base`: the file
//! by its thread or segment id, and the byte it ends at). A thread taken back to its start has
//! no base.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use crate::json::{number_int, obj_at, parse_object, str_at};
use crate::store::newest_file;

/// Files followed back from the newest one; a longer chain is cut at its old end.
const MAXIMUM_BASES: usize = 64;
/// The longest header read; it holds the agent's instructions.
const HEADER_LIMIT: u64 = 4 << 20;

/// The parts of earlier files `path` continues, oldest first: each file and the byte its part
/// ends at.
pub(crate) fn bases(path: &Path) -> Vec<(PathBuf, u64)> {
    let mut bases: Vec<(PathBuf, u64)> = Vec::new();
    let mut current = path.to_path_buf();
    while bases.len() < MAXIMUM_BASES {
        let Some((id, end)) = history_base(&current) else { break };
        let Some(file) = locate(&current, &id) else { break };
        if file == current || bases.iter().any(|(known, _)| *known == file) {
            break;
        }
        bases.push((file.clone(), end));
        current = file;
    }
    bases.reverse();
    bases
}

fn history_base(path: &Path) -> Option<(String, u64)> {
    let mut line = Vec::new();
    BufReader::new(File::open(path).ok()?.take(HEADER_LIMIT)).read_until(b'\n', &mut line).ok()?;
    let record = parse_object(&line)?;
    let base = obj_at(obj_at(&record, "payload")?, "history_base")?;
    let end = number_int(base.get("end_byte_offset"))?;
    Some((str_at(base, "thread_id")?.to_owned(), u64::try_from(end).ok()?))
}

/// The file of thread or segment `id`: next to `path`, else anywhere in its sessions folder
/// (`sessions/YYYY/MM/DD`), as a thread can go on on another day.
fn locate(path: &Path, id: &str) -> Option<PathBuf> {
    let endings = [format!("-{id}.jsonl"), format!("_{id}.jsonl")];
    let matches = |name: &str| name.starts_with("rollout-") && endings.iter().any(|end| name.ends_with(end));
    let folder = path.parent()?;
    let beside = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .find(|entry| matches(&entry.file_name().to_string_lossy()))
        .map(|entry| entry.path());
    beside.or_else(|| newest_file(folder.ancestors().nth(3)?, &matches))
}

/// Whether `name` is a file of `thread_id`.
pub(crate) fn is_segment(name: &str, thread_id: &str) -> bool {
    name.starts_with("rollout-")
        && name.ends_with(".jsonl")
        && (name.ends_with(&format!("-{thread_id}.jsonl")) || name.contains(&format!("-{thread_id}_")))
}

/// The file the thread went on in after `path`, when it is in the same folder or in today's.
/// File names start with their time, so the later file sorts last.
pub(crate) fn newer(path: &Path, thread_id: &str) -> Option<PathBuf> {
    let current = path.file_name()?.to_string_lossy().into_owned();
    let folder = path.parent()?;
    let today = folder
        .ancestors()
        .nth(3)
        .map(|sessions| sessions.join(chrono::Local::now().format("%Y/%m/%d").to_string()))
        .filter(|today| today != folder);
    [Some(folder.to_path_buf()), today]
        .into_iter()
        .flatten()
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flat_map(|entries| entries.flatten())
        .map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path()))
        .filter(|(name, _)| *name > current && is_segment(name, thread_id))
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, path)| path)
}
