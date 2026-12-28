//! Reads explorer decorations, Source Control changes, and diffs from git.
//! Every call blocks on a child process, so callers run it off the UI thread.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use crate::branch::{current_branch, repository_root};
use crate::changes::{GitChangeArea, GitChangeList, GitFileDiff};
use crate::status::GitStatusSnapshot;

/// Larger diffs are not shown, like files over the editor's size limit.
pub const MAXIMUM_DIFF_BYTES: usize = 8 * 1024 * 1024;
/// Untracked files get their lines counted for the Source Control list,
/// but only this many, and only files up to [`MAXIMUM_COUNTED_FILE_BYTES`].
pub const MAXIMUM_COUNTED_UNTRACKED_FILES: usize = 500;
pub const MAXIMUM_COUNTED_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// The git executable to run, or `None` when none is installed.
///
/// On macOS `/usr/bin/git` is only a shim: without developer tools it pops an install
/// dialog instead of running, so it is used only when the tools it forwards to exist.
/// Elsewhere the first `git` on `PATH` is used.
pub fn executable() -> Option<&'static Path> {
    EXECUTABLE.as_deref()
}

static EXECUTABLE: LazyLock<Option<PathBuf>> = LazyLock::new(find_executable);

#[cfg(target_os = "macos")]
fn find_executable() -> Option<PathBuf> {
    for path in ["/opt/homebrew/bin/git", "/usr/local/bin/git"] {
        if is_executable(Path::new(path)) {
            return Some(PathBuf::from(path));
        }
    }
    let developer_tool_gits = [
        "/Library/Developer/CommandLineTools/usr/bin/git",
        "/Applications/Xcode.app/Contents/Developer/usr/bin/git",
    ];
    if developer_tool_gits.iter().any(|path| is_executable(Path::new(path))) {
        return Some(PathBuf::from("/usr/bin/git"));
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn find_executable() -> Option<PathBuf> {
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(name)).find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// Decorations for the working tree at `root`: per-path status and ignored paths from a
/// single `git status --porcelain=v2 -z --untracked-files=all --ignored=traditional` call.
pub fn snapshot(root: &Path) -> GitStatusSnapshot {
    let Some(status) =
        run(&["status", "--porcelain=v2", "-z", "--untracked-files=all", "--ignored=traditional"], root)
    else {
        return GitStatusSnapshot::empty();
    };
    let (entries, ignored) = GitStatusSnapshot::parse_status_and_ignored(&status);
    GitStatusSnapshot::new(&entries, ignored)
}

/// Ignored files, and ignored folders as one entry each.
pub fn ignored_paths(root: &Path) -> HashSet<String> {
    let data = run(&["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"], root)
        .unwrap_or_default();
    GitStatusSnapshot::parse_ignored(&data)
}

/// The Source Control list for the working tree at `root`, with line
/// counts, or `None` when git cannot read it.
pub fn changes(root: &Path) -> Option<GitChangeList> {
    changes_inner(root, false).0
}

/// The Source Control list AND ignored paths from a single `git status` invocation
/// (`--ignored=traditional`), avoiding a separate `git ls-files --ignored` spawn.
pub fn changes_with_ignored(root: &Path) -> (Option<GitChangeList>, HashSet<String>) {
    changes_inner(root, true)
}

fn changes_inner(root: &Path, include_ignored: bool) -> (Option<GitChangeList>, HashSet<String>) {
    let args: &[&str] = if include_ignored {
        &["status", "--porcelain=v2", "-z", "--branch", "--untracked-files=all", "--ignored=traditional"]
    } else {
        &["status", "--porcelain=v2", "-z", "--branch", "--untracked-files=all"]
    };
    let Some(status) = run(args, root) else {
        return (None, HashSet::new());
    };
    let (mut list, ignored) = GitChangeList::parse_status_and_ignored(&status);
    for area in [GitChangeArea::Unstaged, GitChangeArea::Staged] {
        if !list.changes.iter().any(|change| change.area == area) {
            continue;
        }
        let mut arguments = vec!["diff", "-z", "--numstat", "--no-renames", "--no-ext-diff", "--no-textconv"];
        if area == GitChangeArea::Staged {
            arguments.push("--cached");
        }
        if let Some(data) = run(&arguments, root) {
            list.apply_line_counts(&GitChangeList::parse_numstat(&data), area);
        }
    }
    let untracked = list.changes.iter_mut().filter(|change| change.area == GitChangeArea::Untracked);
    for change in untracked.take(MAXIMUM_COUNTED_UNTRACKED_FILES) {
        let path = root.join(&change.path);
        // Like Foundation's resource values, a symlink is not a regular file: never
        // follow it out of the repository.
        let Ok(metadata) = std::fs::symlink_metadata(&path) else { continue };
        if !metadata.is_file() || metadata.len() > MAXIMUM_COUNTED_FILE_BYTES {
            continue;
        }
        let Some(lines) = std::fs::read(&path).ok().and_then(|data| GitChangeList::line_count(&data)) else {
            continue;
        };
        change.lines_added = Some(lines);
        change.lines_deleted = Some(0);
    }
    (Some(list), ignored)
}

/// The whole-file diff of `relative_path`: HEAD against the index when
/// `staged`, else the index against the working tree, where an untracked
/// file is all additions.
pub fn diff(root: &Path, relative_path: &str, staged: bool) -> GitFileDiff {
    if executable().is_none() {
        return GitFileDiff::Unavailable;
    }
    let unified = format!("--unified={}", i32::MAX);
    // Every line as context, so the view shows the whole file.
    let options = ["--no-color", "--no-ext-diff", "--no-textconv", "--no-renames", unified.as_str()];
    // Pathspec magic would read `[id].tsx` as a pattern.
    let mut arguments = vec!["--literal-pathspecs", "diff"];
    if staged {
        arguments.push("--cached");
    }
    arguments.extend(options);
    arguments.extend(["--", relative_path]);
    match execute(&arguments, root, &[0], MAXIMUM_DIFF_BYTES) {
        Output::Failed => return GitFileDiff::Unavailable,
        Output::TooLarge => return GitFileDiff::TooLarge,
        Output::Data(data) => {
            if staged || !data.is_empty() {
                return GitFileDiff::parse(&data);
            }
        }
    }
    // An untracked file has no index entry for `git diff` to compare.
    let listed = run(
        &["--literal-pathspecs", "ls-files", "-z", "--others", "--exclude-standard", "--", relative_path],
        root,
    );
    if listed.is_none_or(|listed| listed.is_empty()) {
        return GitFileDiff::NoChanges;
    }
    let mut arguments = vec!["diff", "--no-index"];
    arguments.extend(options);
    arguments.extend(["--", "/dev/null", relative_path]);
    // `--no-index` exits with 1 when the files differ.
    match execute(&arguments, root, &[0, 1], MAXIMUM_DIFF_BYTES) {
        Output::Failed => GitFileDiff::Unavailable,
        Output::TooLarge => GitFileDiff::TooLarge,
        Output::Data(data) => GitFileDiff::parse(&data),
    }
}

/// One local git branch in a repository, with its last commit time and whether another
/// worktree currently has it checked out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    /// Tip commit's committer timestamp (Unix seconds), if known.
    pub committer_timestamp: Option<i64>,
    /// Path of another linked/main worktree that has this branch checked out, if any.
    pub worktree_path: Option<String>,
}

/// The local branches of a working tree, plus its current branch and uncommitted-file count.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchList {
    pub current_branch: Option<String>,
    pub changed_files: usize,
    pub branches: Vec<BranchInfo>,
}

/// Lists local branches for the repository containing `cwd`, sorted with the current branch
/// first and remaining branches by most recent commit. Returns `None` outside a git repo or
/// when git is unavailable.
pub fn branches(cwd: &Path) -> Option<BranchList> {
    let cwd_str = cwd.to_string_lossy();
    let root = repository_root(&cwd_str)?;
    let canonical_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());

    let refs = run(
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(HEAD)%00%(refname:short)%00%(committerdate:unix)",
            "refs/heads",
        ],
        &root,
    )?;

    let worktrees = run(&["worktree", "list", "--porcelain"], &root)
        .map(|data| parse_other_worktrees(&data, &canonical_root))
        .unwrap_or_default();

    let changed_files = run(&["status", "--porcelain=v2", "-z", "--untracked-files=all"], &root)
        .map(|status| {
            let paths: HashSet<String> =
                GitStatusSnapshot::parse_status(&status).into_iter().map(|(path, _)| path).collect();
            paths.len()
        })
        .unwrap_or(0);

    let mut list = parse_for_each_ref(&refs, &worktrees);
    let mut active = list.iter().find(|b| b.is_current).map(|b| b.name.clone());
    if active.is_none() {
        active = current_branch(&root.to_string_lossy());
        if let Some(ref name) = active
            && list.is_empty()
        {
            list.push(BranchInfo {
                name: name.clone(),
                is_current: true,
                committer_timestamp: None,
                worktree_path: None,
            });
        }
    }
    list.sort_by(|a, b| {
        b.is_current
            .cmp(&a.is_current)
            .then_with(|| b.committer_timestamp.cmp(&a.committer_timestamp))
            .then_with(|| a.name.cmp(&b.name))
    });

    Some(BranchList { current_branch: active, changed_files, branches: list })
}

/// Checks out an existing local `branch` in the working tree containing `cwd`.
pub fn checkout_branch(cwd: &Path, branch: &str) -> Result<(), String> {
    if branch.is_empty() || branch.starts_with('-') {
        return Err("Invalid branch name.".into());
    }
    let root = repository_root(&cwd.to_string_lossy()).ok_or_else(|| "Not a git repository.".to_owned())?;
    let executable = executable().ok_or_else(|| "git is not installed.".to_owned())?;
    let mut command = Command::new(executable);
    command
        .arg("-C")
        .arg(&root)
        .args(["checkout", branch])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().map_err(|err| format!("Could not run git: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if !stderr.is_empty() {
        return Err(stderr);
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !stdout.is_empty() {
        return Err(stdout);
    }
    Err(format!("git checkout {branch} failed."))
}

fn parse_for_each_ref(data: &[u8], other_worktrees: &HashMap<String, String>) -> Vec<BranchInfo> {
    let text = String::from_utf8_lossy(data);
    let mut branches = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split('\0');
        let head = parts.next().unwrap_or("");
        let Some(name) = parts.next().filter(|n| !n.is_empty()) else { continue };
        let timestamp = parts.next().and_then(|s| s.trim().parse::<i64>().ok());
        let is_current = head.trim() == "*";
        let worktree_path = if is_current { None } else { other_worktrees.get(name).cloned() };
        branches.push(BranchInfo {
            name: name.to_owned(),
            is_current,
            committer_timestamp: timestamp,
            worktree_path,
        });
    }
    branches
}

/// Maps `branch_name -> worktree_path` for every worktree other than `canonical_root`.
fn parse_other_worktrees(data: &[u8], canonical_root: &Path) -> HashMap<String, String> {
    let text = String::from_utf8_lossy(data);
    let mut map = HashMap::new();
    let mut current_path: Option<String> = None;
    let mut current_branch: Option<String> = None;
    let flush = |path: &mut Option<String>,
                 branch: &mut Option<String>,
                 map: &mut HashMap<String, String>| {
        if let (Some(wt_path), Some(wt_branch)) = (path.take(), branch.take()) {
            let wt_canonical = std::fs::canonicalize(&wt_path).unwrap_or_else(|_| PathBuf::from(&wt_path));
            if wt_canonical != canonical_root {
                map.insert(wt_branch, wt_path);
            }
        } else {
            *path = None;
            *branch = None;
        }
    };
    for line in text.lines() {
        if line.is_empty() {
            flush(&mut current_path, &mut current_branch, &mut map);
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            current_path = Some(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix("branch refs/heads/") {
            current_branch = Some(rest.to_owned());
        }
    }
    flush(&mut current_path, &mut current_branch, &mut map);
    map
}

/// Exact root-relative paths of every tracked or untracked, non-ignored file (names
/// that aren't valid UTF-8 kept as they are on disk), or `None` when `root` is not a git
/// working tree.
pub fn list_files(root: &Path) -> Option<Vec<PathBuf>> {
    let data = run(&["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--deduplicate"], root)?;
    Some(data.split(|byte| *byte == 0).filter(|record| !record.is_empty()).map(path_from_git).collect())
}

/// git prints paths as raw bytes with `-z`: exact on Unix; UTF-8 on Windows.
fn path_from_git(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Runs git in `directory`, returning stdout on a zero exit status.
fn run(arguments: &[&str], directory: &Path) -> Option<Vec<u8>> {
    match execute(arguments, directory, &[0], usize::MAX) {
        Output::Data(data) => Some(data),
        _ => None,
    }
}

enum Output {
    Data(Vec<u8>),
    Failed,
    TooLarge,
}

/// Runs git in `directory`. Output beyond `byte_limit` stops git rather
/// than being buffered.
fn execute(arguments: &[&str], directory: &Path, accepted_statuses: &[i32], byte_limit: usize) -> Output {
    let Some(executable) = executable() else { return Output::Failed };
    let mut command = Command::new(executable);
    // Reading must never take the index lock or rewrite the index: either
    // would race the user's own git commands and wake the file watcher.
    command
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window flashing up for every git call.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut child) = command.spawn() else { return Output::Failed };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Output::Failed;
    };
    let mut data = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                data.extend_from_slice(&chunk[..count]);
                if data.len() > byte_limit {
                    let _ = child.kill();
                    drop(stdout);
                    let _ = child.wait();
                    return Output::TooLarge;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    match child.wait() {
        Ok(status) if status.code().is_some_and(|code| accepted_statuses.contains(&code)) => {
            Output::Data(data)
        }
        _ => Output::Failed,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::changes::{GitDiffLine, GitDiffLineKind};
    use crate::status::GitFileStatus;

    pub(crate) fn git(arguments: &[&str], directory: &Path) {
        let executable = executable().expect("git is installed");
        let status = Command::new(executable)
            .arg("-C")
            .arg(directory)
            .args(arguments)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {arguments:?} failed");
    }

    pub(crate) fn commit(directory: &Path) {
        git(
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-qm",
                "init",
            ],
            directory,
        );
    }

    fn write(text: &str, path: &str, root: &Path) {
        std::fs::write(root.join(path), text).expect("write");
    }

    #[test]
    fn reading_a_real_repository_lists_changes_with_counts_and_whole_file_diffs() {
        if executable().is_none() {
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        git(&["init", "-q"], root);
        write("one\ntwo\nthree\n", "app.swift", root);
        write("x\n", "[id].tsx", root);
        git(&["add", "."], root);
        commit(root);
        write("one\n2\nthree\n", "app.swift", root);
        git(&["add", "app.swift"], root);
        write("one\n2\nthree\nfour\n", "app.swift", root);
        write("y\n", "[id].tsx", root);
        write("new\nfile", "fresh.txt", root);

        let list = changes(root).expect("changes");

        let rows: Vec<String> = list
            .changes
            .iter()
            .map(|c| {
                let count = |n: Option<usize>| n.map_or("-1".to_owned(), |n| n.to_string());
                format!("{} {} +{} -{}", c.area.title(), c.path, count(c.lines_added), count(c.lines_deleted))
            })
            .collect();
        assert_eq!(
            rows,
            [
                "Changes [id].tsx +1 -1",
                "Changes app.swift +1 -0",
                "Staged Changes app.swift +1 -1",
                "Untracked Files fresh.txt +2 -0",
            ]
        );

        use GitDiffLineKind::{Added, Context, Removed};
        assert_eq!(
            diff(root, "app.swift", true),
            GitFileDiff::Text(vec![
                GitDiffLine::new(Context, Some(1), Some(1), "one"),
                GitDiffLine::new(Removed, Some(2), None, "two"),
                GitDiffLine::new(Added, None, Some(2), "2"),
                GitDiffLine::new(Context, Some(3), Some(3), "three"),
            ])
        );
        let GitFileDiff::Text(unstaged) = diff(root, "app.swift", false) else {
            panic!("Expected the working-tree diff");
        };
        assert_eq!(unstaged.iter().map(|l| l.kind).collect::<Vec<_>>(), [Context, Context, Context, Added]);
        assert_eq!(unstaged.last().map(|l| l.text.as_str()), Some("four"));

        assert_eq!(
            diff(root, "[id].tsx", false),
            GitFileDiff::Text(vec![
                GitDiffLine::new(Removed, Some(1), None, "x"),
                GitDiffLine::new(Added, None, Some(1), "y"),
            ])
        );
        assert_eq!(
            diff(root, "fresh.txt", false),
            GitFileDiff::Text(vec![
                GitDiffLine::new(Added, None, Some(1), "new"),
                GitDiffLine::new(Added, None, Some(2), "file"),
            ])
        );
        assert_eq!(diff(root, "[id].tsx", true), GitFileDiff::NoChanges);
    }

    #[test]
    fn diffs_over_the_byte_limit_are_too_large() {
        if executable().is_none() {
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        git(&["init", "-q"], root);
        let line = "x".repeat(1023) + "\n";
        write(&line.repeat(MAXIMUM_DIFF_BYTES / 1024 + 16), "big.txt", root);

        assert_eq!(diff(root, "big.txt", false), GitFileDiff::TooLarge);
    }

    #[test]
    fn reading_a_real_repository_reports_changes_and_ignored_paths() {
        if executable().is_none() {
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        git(&["init", "-q"], root);
        write("ignored/\n", ".gitignore", root);
        std::fs::create_dir_all(root.join("ignored")).expect("mkdir");
        write("", "ignored/cache.bin", root);
        write("one", "tracked.txt", root);
        git(&["add", "tracked.txt", ".gitignore"], root);
        commit(root);
        write("two", "tracked.txt", root);
        write("", "fresh.txt", root);

        let snapshot = snapshot(root);

        let expected: std::collections::HashMap<String, GitFileStatus> = [
            ("tracked.txt".to_owned(), GitFileStatus::Modified),
            ("fresh.txt".to_owned(), GitFileStatus::Untracked),
        ]
        .into();
        assert_eq!(snapshot.file_statuses, expected);
        assert!(snapshot.is_ignored("ignored/cache.bin"));
        let mut files = list_files(root).expect("files");
        files.sort();
        assert_eq!(files, [".gitignore", "fresh.txt", "tracked.txt"].map(PathBuf::from));
    }

    #[cfg(unix)]
    #[test]
    fn untracked_symlinks_are_not_followed_when_counting_lines() {
        if executable().is_none() {
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        let root = temp.path();
        git(&["init", "-q"], root);
        std::fs::write(outside.path().join("target.txt"), "a\nb\nc\n").expect("write");
        std::os::unix::fs::symlink(outside.path().join("target.txt"), root.join("link.txt"))
            .expect("symlink");

        let list = changes(root).expect("changes");

        let link = list.changes.iter().find(|c| c.path == "link.txt").expect("listed");
        assert_eq!((link.lines_added, link.lines_deleted), (None, None));
    }

    /// Names that aren't valid UTF-8 (possible on Linux) come back exactly as on disk.
    #[cfg(target_os = "linux")]
    #[test]
    fn listed_files_keep_names_that_are_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        if executable().is_none() {
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        git(&["init", "-q"], temp.path());
        let name = std::ffi::OsStr::from_bytes(b"bad\xffname.txt");
        std::fs::write(temp.path().join(name), "x").expect("write");

        assert_eq!(list_files(temp.path()), Some(vec![PathBuf::from(name)]));
    }

    #[test]
    fn git_paths_keep_their_bytes() {
        assert_eq!(path_from_git(b"src/a b.rs"), PathBuf::from("src/a b.rs"));
    }

    #[test]
    fn branches_lists_local_branches_worktree_owners_dirty_count_and_checks_out() {
        if executable().is_none() {
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("repo");
        std::fs::create_dir_all(&root).expect("mkdir");
        git(&["init", "-q", "-b", "main"], &root);
        write("one\n", "a.txt", &root);
        git(&["add", "."], &root);
        commit(&root);

        // Create a second local branch and a linked worktree on a third branch.
        git(&["branch", "feat/switch-target"], &root);
        let wt = temp.path().join("wt-busy");
        git(&["worktree", "add", "-q", "-b", "feat/in-worktree", &wt.to_string_lossy()], &root);

        // Clean repo: main is current, feat/in-worktree carries the linked worktree path.
        let listed = branches(&root).expect("branches");
        assert_eq!(listed.current_branch.as_deref(), Some("main"));
        assert_eq!(listed.changed_files, 0);
        assert_eq!(listed.branches[0].name, "main");
        assert!(listed.branches[0].is_current);
        assert_eq!(listed.branches[0].worktree_path, None);

        let target = listed.branches.iter().find(|b| b.name == "feat/switch-target").expect("target");
        assert!(!target.is_current);
        assert_eq!(target.worktree_path, None);
        assert!(target.committer_timestamp.is_some());

        let busy = listed.branches.iter().find(|b| b.name == "feat/in-worktree").expect("busy");
        assert!(!busy.is_current);
        assert!(busy.worktree_path.as_deref().is_some_and(|p| p.ends_with("wt-busy")));

        // Dirty file counts once even when both staged and unstaged.
        write("two\n", "a.txt", &root);
        git(&["add", "a.txt"], &root);
        write("three\n", "a.txt", &root);
        write("new\n", "b.txt", &root);
        let dirty = branches(&root).expect("dirty branches");
        assert_eq!(dirty.changed_files, 2);

        // Clean up and switch branch.
        git(&["reset", "-q", "--hard", "HEAD"], &root);
        std::fs::remove_file(root.join("b.txt")).expect("rm");
        checkout_branch(&root, "feat/switch-target").expect("checkout");
        let after = branches(&root).expect("after");
        assert_eq!(after.current_branch.as_deref(), Some("feat/switch-target"));
        assert_eq!(after.branches[0].name, "feat/switch-target");
        assert!(after.branches[0].is_current);
    }

    #[test]
    fn changes_with_ignored_reads_changes_and_ignored_paths_in_one_status_call() {
        if executable().is_none() {
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        git(&["init", "-q"], root);
        write("target/\n*.log\n", ".gitignore", root);
        std::fs::create_dir_all(root.join("target/debug")).expect("mkdir");
        write("bin", "target/debug/app", root);
        write("noise", "app.log", root);
        write("v1\n", "main.rs", root);
        git(&["add", ".gitignore", "main.rs"], root);
        commit(root);
        write("v2\n", "main.rs", root);

        let (list, ignored) = changes_with_ignored(root);
        let list = list.expect("change list");
        assert_eq!(list.changes.len(), 1);
        assert_eq!(list.changes[0].path, "main.rs");
        let ignored_snapshot = GitStatusSnapshot::new(&[], ignored);
        assert!(ignored_snapshot.is_ignored("target/debug/app"));
        assert!(ignored_snapshot.is_ignored("app.log"));
        assert!(!ignored_snapshot.is_ignored("main.rs"));
    }
}
