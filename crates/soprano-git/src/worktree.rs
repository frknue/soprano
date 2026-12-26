//! Git worktree creation and cleanup for isolated orchestrated subagents.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::branch::{current_branch, repository_root};
use crate::reader::executable;

/// Metadata for a linked git worktree created for an orchestrated subagent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeInfo {
    /// Absolute path of the created worktree checkout.
    pub path: PathBuf,
    /// Branch name created for this worktree (e.g. `soprano/sub-review-a1b2c3`).
    pub branch: String,
    /// Root of the source repository that owns this linked worktree.
    pub repo_root: PathBuf,
}

/// Turns a free-form task title into a short git-branch-safe slug.
fn slugify(text: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 24 {
            break;
        }
    }
    out.trim_matches('-').to_owned()
}

/// Creates a new linked git worktree rooted at `worktrees_base` starting from the current `HEAD`
/// of the repository containing `repo_cwd`.
pub fn create_worktree(
    repo_cwd: &Path,
    worktrees_base: &Path,
    task_id: &str,
    title: Option<&str>,
) -> Result<WorktreeInfo, String> {
    let git = executable().ok_or_else(|| "git executable not found".to_owned())?;
    let repo_root = repository_root(&repo_cwd.to_string_lossy())
        .ok_or_else(|| format!("{} is not inside a git repository", repo_cwd.display()))?;

    let repo_name = repo_root
        .file_name()
        .map(|n| slugify(&n.to_string_lossy()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "repo".into());
    let id_slug = slugify(task_id);
    let id_short = if id_slug.is_empty() { "task" } else { &id_slug[..id_slug.len().min(12)] };
    let title_slug = title.map(slugify).filter(|s| !s.is_empty());

    let branch = match &title_slug {
        Some(slug) => format!("soprano/{slug}-{id_short}"),
        None => format!("soprano/sub-{id_short}"),
    };
    let dir_name = match &title_slug {
        Some(slug) => format!("{repo_name}-{slug}-{id_short}"),
        None => format!("{repo_name}-{id_short}"),
    };
    let worktree_path = worktrees_base.join(dir_name);
    if let Some(parent) = worktree_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create worktree directory {}: {e}", parent.display()))?;
    }

    let output = Command::new(git)
        .args(["worktree", "add", "-b", &branch, &worktree_path.to_string_lossy(), "HEAD"])
        .current_dir(&repo_root)
        .output()
        .map_err(|e| format!("Failed to run git worktree add: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "git worktree add failed".into()
        } else {
            format!("git worktree add failed: {stderr}")
        });
    }

    Ok(WorktreeInfo { path: worktree_path, branch, repo_root })
}

/// Removes a linked git worktree created by [`create_worktree`].
pub fn remove_worktree(info: &WorktreeInfo) -> Result<(), String> {
    let git = executable().ok_or_else(|| "git executable not found".to_owned())?;
    let output = Command::new(git)
        .args(["worktree", "remove", "--force", &info.path.to_string_lossy()])
        .current_dir(&info.repo_root)
        .output()
        .map_err(|e| format!("Failed to run git worktree remove: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "git worktree remove failed".into()
        } else {
            format!("git worktree remove failed: {stderr}")
        });
    }
    Ok(())
}

/// Returns the current branch name of `cwd`, if it is inside a git repository.
pub fn branch_name(cwd: &Path) -> Option<String> {
    current_branch(&cwd.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(args: &[&str], dir: &Path) {
        let git = executable().expect("git installed");
        let status = Command::new(git)
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Soprano")
            .env("GIT_AUTHOR_EMAIL", "soprano@example.test")
            .env("GIT_COMMITTER_NAME", "Soprano")
            .env("GIT_COMMITTER_EMAIL", "soprano@example.test")
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn creating_and_removing_an_orchestrator_worktree_isolates_a_branch() {
        let root = tempfile::tempdir().expect("temp");
        let repo = root.path().join("my-app");
        let base = root.path().join("worktrees");
        std::fs::create_dir_all(&repo).expect("mkdir");
        git(&["init", "-b", "main"], &repo);
        std::fs::write(repo.join("README.md"), "hello\n").expect("write");
        git(&["add", "."], &repo);
        git(&["commit", "-m", "init"], &repo);

        let info = create_worktree(&repo, &base, "orch-42", Some("Review PR #4")).expect("worktree");
        assert!(info.path.is_dir());
        assert_eq!(info.branch, "soprano/review-pr-4-orch-42");
        assert_eq!(branch_name(&info.path).as_deref(), Some("soprano/review-pr-4-orch-42"));
        assert!(info.path.join("README.md").is_file());

        remove_worktree(&info).expect("remove");
        assert!(!info.path.exists());
    }

    #[test]
    fn creating_a_worktree_outside_a_git_repo_reports_an_error() {
        let dir = tempfile::tempdir().expect("temp");
        let err = create_worktree(dir.path(), &dir.path().join("wt"), "orch-1", None).unwrap_err();
        assert!(err.contains("not inside a git repository"), "{err}");
    }
}
