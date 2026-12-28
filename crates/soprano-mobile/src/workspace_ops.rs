//! Git, diff review, worktree, and repository file operations for Soprano's mobile API.
//!
//! Every path is confined to the projects and thread working directories currently known in the
//! mobile snapshot so a mobile client cannot traverse outside Soprano's workspaces.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use soprano_git::branch::{current_branch, repository_root};
use soprano_git::changes::GitChangeArea;
use soprano_git::reader::{self, executable};
use soprano_git::worktree::create_worktree;

use crate::protocol::MobileSnapshot;

const MAX_DIFF_BYTES: usize = 128 * 1024;
const MAX_TEXT_FILE_BYTES: usize = 256 * 1024;
const MAX_IMAGE_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SEARCH_RESULTS: usize = 80;
const MAX_SEARCH_WALK: usize = 15_000;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".build",
    "DerivedData",
    ".next",
    "dist",
    "build",
    ".venv",
    "__pycache__",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileGitStatus {
    pub repo_root: String,
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    pub changes: Vec<MobileGitChange>,
    pub branches: Vec<String>,
    pub worktrees: Vec<MobileGitWorktree>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileGitChange {
    pub path: String,
    /// `"staged" | "unstaged" | "untracked"`
    pub area: String,
    /// Single-letter status (`M`, `A`, `D`, `R`, `?`, `U`).
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileGitWorktree {
    pub path: String,
    pub branch: String,
    pub is_current: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileGitDiff {
    pub path: String,
    pub staged: bool,
    pub diff: String,
    pub is_binary: bool,
    pub too_large: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileGitActionResult {
    pub ok: bool,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileWorktreeCreated {
    pub ok: bool,
    pub path: String,
    pub branch: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileDirListing {
    pub root: String,
    pub path: String,
    pub entries: Vec<MobileFileEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileFileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_status: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileFileSearchResult {
    pub root: String,
    pub query: String,
    pub matches: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileFileContent {
    pub path: String,
    pub size: u64,
    pub is_binary: bool,
    pub is_image: bool,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Validates that `requested_cwd` is inside one of the projects or active threads in `snapshot`.
pub fn resolve_allowed_cwd(requested_cwd: &str, snapshot: &MobileSnapshot) -> Result<PathBuf, String> {
    let trimmed = requested_cwd.trim();
    if trimmed.is_empty() {
        return Err("Missing working directory.".into());
    }
    let canonical =
        std::fs::canonicalize(trimmed).map_err(|_| format!("Directory does not exist: {trimmed}"))?;
    if !canonical.is_dir() {
        return Err("Requested path is not a directory.".into());
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    for project in &snapshot.projects {
        if let Ok(p) = std::fs::canonicalize(&project.path) {
            roots.push(p);
        }
    }
    for thread in &snapshot.threads {
        if let Some(cwd) = &thread.cwd
            && let Ok(p) = std::fs::canonicalize(cwd)
        {
            roots.push(p);
        }
    }
    if let Ok(wt_dir) = std::fs::canonicalize(worktrees_base_dir()) {
        roots.push(wt_dir);
    }

    if roots.iter().any(|root| canonical.starts_with(root)) {
        return Ok(canonical);
    }
    Err("That path is outside Soprano's known projects.".into())
}

/// Resolves a relative path inside `root`, rejecting any traversal or symlink escape.
pub fn resolve_subpath(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let cleaned = relative.trim().trim_start_matches('/');
    if cleaned.is_empty() {
        return Ok(root.to_path_buf());
    }
    let rel = Path::new(cleaned);
    for component in rel.components() {
        if matches!(component, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
            return Err("Invalid path.".into());
        }
    }
    let joined = root.join(rel);
    let canonical = std::fs::canonicalize(&joined).map_err(|_| format!("Path not found: {cleaned}"))?;
    if !canonical.starts_with(root) {
        return Err("Path escapes the project directory.".into());
    }
    Ok(canonical)
}

fn worktrees_base_dir() -> PathBuf {
    soprano_platform::paths::data_dir(&soprano_platform::AppIdentity::current()).join("worktrees")
}

fn run_git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let git = executable().ok_or_else(|| "git is not installed on this computer.".to_owned())?;
    let output = Command::new(git)
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("Failed to run git: {e}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        Err(if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("git {} failed.", args.first().copied().unwrap_or_default())
        })
    }
}

pub fn git_status(cwd: &Path) -> Result<MobileGitStatus, String> {
    let repo_root = repository_root(&cwd.to_string_lossy())
        .ok_or_else(|| "This folder is not a git repository.".to_owned())?;
    let branch = current_branch(&repo_root.to_string_lossy()).unwrap_or_else(|| "HEAD".into());
    let list = reader::changes(&repo_root)
        .ok_or_else(|| "Could not read git status for this repository.".to_owned())?;

    let changes = list
        .changes
        .iter()
        .map(|c| MobileGitChange {
            path: c.path.clone(),
            area: match c.area {
                GitChangeArea::Staged => "staged",
                GitChangeArea::Unstaged | GitChangeArea::Conflicts => "unstaged",
                GitChangeArea::Untracked => "untracked",
            }
            .to_owned(),
            status: c.letter().to_owned(),
            added: c.lines_added,
            deleted: c.lines_deleted,
        })
        .collect();

    let (ahead, behind) = ahead_behind(&repo_root);
    let branches = local_branches(&repo_root);
    let worktrees = list_worktrees(&repo_root);

    Ok(MobileGitStatus {
        repo_root: repo_root.to_string_lossy().into_owned(),
        branch,
        ahead,
        behind,
        changes,
        branches,
        worktrees,
    })
}

fn ahead_behind(root: &Path) -> (u32, u32) {
    let Ok(out) = run_git(root, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"]) else {
        return (0, 0);
    };
    let text = String::from_utf8_lossy(&out);
    let mut parts = text.split_whitespace();
    let ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (ahead, behind)
}

fn local_branches(root: &Path) -> Vec<String> {
    let Ok(out) =
        run_git(root, &["for-each-ref", "--sort=-committerdate", "--format=%(refname:short)", "refs/heads"])
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(50)
        .map(str::to_owned)
        .collect()
}

fn list_worktrees(root: &Path) -> Vec<MobileGitWorktree> {
    let Ok(out) = run_git(root, &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut result = Vec::new();
    let mut cur_path: Option<String> = None;
    let mut cur_branch: Option<String> = None;
    let flush = |path: Option<String>, branch: Option<String>, out: &mut Vec<MobileGitWorktree>| {
        if let Some(p) = path {
            let is_current = std::fs::canonicalize(&p).ok().as_ref() == Some(&canonical_root);
            out.push(MobileGitWorktree {
                path: p,
                branch: branch.unwrap_or_else(|| "detached".into()),
                is_current,
            });
        }
    };
    for line in String::from_utf8_lossy(&out).lines() {
        if line.trim().is_empty() {
            flush(cur_path.take(), cur_branch.take(), &mut result);
        } else if let Some(rest) = line.strip_prefix("worktree ") {
            cur_path = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("branch refs/heads/") {
            cur_branch = Some(rest.trim().to_owned());
        }
    }
    flush(cur_path.take(), cur_branch.take(), &mut result);
    result
}

pub fn git_diff(cwd: &Path, relative_path: &str, staged: bool) -> Result<MobileGitDiff, String> {
    let repo_root = repository_root(&cwd.to_string_lossy())
        .ok_or_else(|| "This folder is not a git repository.".to_owned())?;
    let git = executable().ok_or_else(|| "git is not installed on this computer.".to_owned())?;
    let cleaned = relative_path.trim().trim_start_matches('/');
    if cleaned.is_empty() || Path::new(cleaned).components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Invalid file path.".into());
    }

    let mut args = vec!["--literal-pathspecs", "diff", "--no-color", "--no-ext-diff", "--no-textconv"];
    if staged {
        args.push("--cached");
    }
    args.extend(["--", cleaned]);
    let output = Command::new(git)
        .args(&args)
        .current_dir(&repo_root)
        .output()
        .map_err(|e| format!("Failed to run git diff: {e}"))?;
    let mut bytes = output.stdout;

    // Untracked file fallback: diff against /dev/null.
    if bytes.is_empty() && !staged {
        let full = repo_root.join(cleaned);
        if full.is_file() {
            let no_index = Command::new(git)
                .args(["diff", "--no-index", "--no-color", "--no-ext-diff", "--", "/dev/null", cleaned])
                .current_dir(&repo_root)
                .output()
                .map_err(|e| format!("Failed to diff untracked file: {e}"))?;
            bytes = no_index.stdout;
        }
    }

    if bytes.iter().take(4096).any(|&b| b == 0) {
        return Ok(MobileGitDiff {
            path: cleaned.to_owned(),
            staged,
            diff: String::new(),
            is_binary: true,
            too_large: false,
        });
    }

    let too_large = bytes.len() > MAX_DIFF_BYTES;
    let slice = if too_large { &bytes[..MAX_DIFF_BYTES] } else { &bytes[..] };
    let text = String::from_utf8_lossy(slice).into_owned();
    let is_binary = text.contains("Binary files ") && text.contains(" differ");

    Ok(MobileGitDiff {
        path: cleaned.to_owned(),
        staged,
        diff: if is_binary { String::new() } else { text },
        is_binary,
        too_large,
    })
}

pub fn git_stage(cwd: &Path, paths: &[String], all: bool) -> Result<MobileGitActionResult, String> {
    let repo_root = repository_root(&cwd.to_string_lossy())
        .ok_or_else(|| "This folder is not a git repository.".to_owned())?;
    if all {
        run_git(&repo_root, &["add", "-A"])?;
    } else if !paths.is_empty() {
        let mut args: Vec<&str> = vec!["--literal-pathspecs", "add", "--"];
        args.extend(paths.iter().map(String::as_str));
        run_git(&repo_root, &args)?;
    }
    Ok(MobileGitActionResult { ok: true, message: "Staged changes.".into() })
}

pub fn git_unstage(cwd: &Path, paths: &[String], all: bool) -> Result<MobileGitActionResult, String> {
    let repo_root = repository_root(&cwd.to_string_lossy())
        .ok_or_else(|| "This folder is not a git repository.".to_owned())?;
    if all {
        run_git(&repo_root, &["reset", "HEAD"])?;
    } else if !paths.is_empty() {
        let mut args: Vec<&str> = vec!["--literal-pathspecs", "reset", "HEAD", "--"];
        args.extend(paths.iter().map(String::as_str));
        run_git(&repo_root, &args)?;
    }
    Ok(MobileGitActionResult { ok: true, message: "Unstaged changes.".into() })
}

pub fn git_checkout(cwd: &Path, branch: &str, create: bool) -> Result<MobileGitActionResult, String> {
    let repo_root = repository_root(&cwd.to_string_lossy())
        .ok_or_else(|| "This folder is not a git repository.".to_owned())?;
    let name = branch.trim();
    if name.is_empty() {
        return Err("Branch name cannot be empty.".into());
    }
    if create {
        run_git(&repo_root, &["checkout", "-b", name])?;
    } else {
        run_git(&repo_root, &["checkout", name])?;
    }
    Ok(MobileGitActionResult { ok: true, message: format!("Switched to {name}.") })
}

pub fn git_commit(cwd: &Path, message: &str, stage_all: bool) -> Result<MobileGitActionResult, String> {
    let repo_root = repository_root(&cwd.to_string_lossy())
        .ok_or_else(|| "This folder is not a git repository.".to_owned())?;
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err("Commit message cannot be empty.".into());
    }
    if stage_all {
        run_git(&repo_root, &["add", "-A"])?;
    }
    let out = run_git(&repo_root, &["commit", "-m", trimmed])?;
    let summary =
        String::from_utf8_lossy(&out).lines().next().unwrap_or("Committed changes.").trim().to_owned();
    Ok(MobileGitActionResult { ok: true, message: summary })
}

pub fn git_push(cwd: &Path, set_upstream: bool) -> Result<MobileGitActionResult, String> {
    let repo_root = repository_root(&cwd.to_string_lossy())
        .ok_or_else(|| "This folder is not a git repository.".to_owned())?;
    let args: Vec<&str> = if set_upstream { vec!["push", "-u", "origin", "HEAD"] } else { vec!["push"] };
    let out = run_git(&repo_root, &args)?;
    let msg = String::from_utf8_lossy(&out).trim().to_owned();
    Ok(MobileGitActionResult {
        ok: true,
        message: if msg.is_empty() { "Pushed to remote.".into() } else { msg },
    })
}

pub fn git_create_worktree(cwd: &Path, name: &str) -> Result<MobileWorktreeCreated, String> {
    let base = worktrees_base_dir();
    let suffix = format!("{:x}", chrono::Utc::now().timestamp() & 0xfffff);
    let title = name.trim();
    let info = create_worktree(cwd, &base, &suffix, (!title.is_empty()).then_some(title))?;
    Ok(MobileWorktreeCreated {
        ok: true,
        path: info.path.to_string_lossy().into_owned(),
        branch: info.branch,
    })
}

pub fn list_dir(cwd: &Path, relative_path: &str) -> Result<MobileDirListing, String> {
    let target = resolve_subpath(cwd, relative_path)?;
    if !target.is_dir() {
        return Err("Requested path is not a directory.".into());
    }

    // Optional git status badges for files in this repository.
    let git_map: HashMap<String, String> = repository_root(&cwd.to_string_lossy())
        .and_then(|root| reader::changes(&root).map(|list| (root, list)))
        .map(|(root, list)| {
            let mut map = HashMap::new();
            for change in list.changes {
                let abs = root.join(&change.path);
                if let Ok(rel) = abs.strip_prefix(cwd) {
                    map.entry(rel.to_string_lossy().replace('\\', "/"))
                        .or_insert_with(|| change.letter().to_owned());
                }
            }
            map
        })
        .unwrap_or_default();

    let mut entries = Vec::new();
    let read_dir = std::fs::read_dir(&target).map_err(|e| format!("Could not read folder: {e}"))?;
    for entry in read_dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let path_buf = entry.path();
        let rel = path_buf
            .strip_prefix(cwd)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| name.clone());
        let is_dir = meta.is_dir();
        let git_status = git_map.get(&rel).cloned();
        entries.push(MobileFileEntry {
            name,
            path: rel,
            is_dir,
            size: if is_dir { 0 } else { meta.len() },
            git_status,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let normalized_path =
        target.strip_prefix(cwd).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();

    Ok(MobileDirListing { root: cwd.to_string_lossy().into_owned(), path: normalized_path, entries })
}

pub fn search_files(cwd: &Path, query: &str) -> Result<MobileFileSearchResult, String> {
    let needle = query.trim().to_lowercase();
    let mut matches = Vec::new();
    let mut stack = vec![cwd.to_path_buf()];
    let mut visited = 0usize;

    while let Some(dir) = stack.pop() {
        if visited >= MAX_SEARCH_WALK || matches.len() >= MAX_SEARCH_RESULTS {
            break;
        }
        let Ok(read_dir) = std::fs::read_dir(&dir) else { continue };
        for entry in read_dir.flatten() {
            visited += 1;
            if visited >= MAX_SEARCH_WALK || matches.len() >= MAX_SEARCH_RESULTS {
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push(entry.path());
                }
                continue;
            }
            let entry_path = entry.path();
            let Ok(rel) = entry_path.strip_prefix(cwd) else { continue };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if needle.is_empty() || rel_str.to_lowercase().contains(&needle) {
                matches.push(rel_str);
            }
        }
    }
    matches.sort();

    Ok(MobileFileSearchResult {
        root: cwd.to_string_lossy().into_owned(),
        query: query.trim().to_owned(),
        matches,
    })
}

pub fn read_file(cwd: &Path, relative_path: &str) -> Result<MobileFileContent, String> {
    let full = resolve_subpath(cwd, relative_path)?;
    if !full.is_file() {
        return Err("Requested path is not a file.".into());
    }
    let meta = std::fs::metadata(&full).map_err(|e| format!("Could not stat file: {e}"))?;
    let size = meta.len();
    let rel = full
        .strip_prefix(cwd)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| relative_path.to_owned());

    if let Some(mime) = image_mime(&full) {
        if size > MAX_IMAGE_FILE_BYTES as u64 {
            return Ok(MobileFileContent {
                path: rel,
                size,
                is_binary: true,
                is_image: true,
                truncated: true,
                content: None,
                base64: None,
                mime_type: Some(mime.into()),
            });
        }
        let bytes = std::fs::read(&full).map_err(|e| format!("Could not read image: {e}"))?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        return Ok(MobileFileContent {
            path: rel,
            size,
            is_binary: true,
            is_image: true,
            truncated: false,
            content: None,
            base64: Some(encoded),
            mime_type: Some(mime.into()),
        });
    }

    let raw = std::fs::read(&full).map_err(|e| format!("Could not read file: {e}"))?;
    if raw.iter().take(4096).any(|&b| b == 0) {
        return Ok(MobileFileContent {
            path: rel,
            size,
            is_binary: true,
            is_image: false,
            truncated: false,
            content: None,
            base64: None,
            mime_type: None,
        });
    }
    let truncated = raw.len() > MAX_TEXT_FILE_BYTES;
    let slice = if truncated { &raw[..MAX_TEXT_FILE_BYTES] } else { &raw[..] };
    let text = String::from_utf8_lossy(slice).into_owned();
    Ok(MobileFileContent {
        path: rel,
        size,
        is_binary: false,
        is_image: false,
        truncated,
        content: Some(text),
        base64: None,
        mime_type: Some("text/plain".into()),
    })
}

fn image_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "heic" => Some("image/heic"),
        _ => None,
    }
}

const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MobileAttachmentSaved {
    pub path: String,
    pub name: String,
}

/// Saves a mobile-uploaded attachment into Soprano's `attachments/` data directory so any
/// chat or terminal agent can read it by path, matching desktop composer behavior.
pub fn save_attachment(filename: &str, base64_data: &str) -> Result<MobileAttachmentSaved, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(base64_data.trim())
        .map_err(|_| "Invalid base64 attachment payload.".to_owned())?;
    if bytes.is_empty() {
        return Err("Attachment is empty.".into());
    }
    if bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err("Attachment exceeds the 10 MB limit.".into());
    }
    let raw_name = Path::new(filename)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "attachment.bin".into());
    let sanitized: String = raw_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let final_name = if sanitized.is_empty() || sanitized.starts_with('.') {
        format!("file-{sanitized}")
    } else {
        sanitized
    };
    let dir =
        soprano_platform::paths::data_dir(&soprano_platform::AppIdentity::current()).join("attachments");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not prepare attachments folder: {e}"))?;
    let stamp = chrono::Utc::now().timestamp_millis();
    let stored_name = format!("mobile-{stamp}-{final_name}");
    let full = dir.join(&stored_name);
    std::fs::write(&full, &bytes).map_err(|e| format!("Could not save attachment: {e}"))?;
    Ok(MobileAttachmentSaved { path: full.to_string_lossy().into_owned(), name: final_name })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MobileProject;

    #[test]
    fn resolve_subpath_blocks_parent_traversal() {
        let dir = std::env::temp_dir().join(format!("soprano-mobile-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let root = std::fs::canonicalize(&dir).unwrap();
        assert!(resolve_subpath(&root, "../etc/passwd").is_err());
        assert!(resolve_subpath(&root, "").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_allowed_cwd_restricts_to_known_projects() {
        let dir = std::env::temp_dir().join(format!("soprano-mobile-proj-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let snap = MobileSnapshot {
            projects: vec![MobileProject {
                name: "test".into(),
                path: dir.to_string_lossy().into_owned(),
                display_path: "test".into(),
            }],
            ..MobileSnapshot::default()
        };
        assert!(resolve_allowed_cwd(&dir.to_string_lossy(), &snap).is_ok());
        assert!(resolve_allowed_cwd("/etc", &snap).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
