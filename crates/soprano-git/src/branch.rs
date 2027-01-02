//! Resolves and watches git branch names for pane working directories.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak, mpsc};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

type ChangeHandler = Arc<dyn Fn() + Send + Sync>;

/// Resolves and watches git branch names for pane working directories.
///
/// Watch creation and teardown can block for seconds on macOS. A single worker owns
/// the watchers and never starts or drops one under the cache lock. Callbacks run on
/// background threads, so UI callers hop back to their main thread.
#[derive(Default)]
pub struct GitBranchMonitor {
    inner: Arc<Mutex<Inner>>,
    worker: OnceLock<WatchWorker>,
}

struct WatchWorker {
    wake: mpsc::SyncSender<()>,
    // Dropping the handle detaches the worker. Closing the sender tells it to stop.
    _thread: std::thread::JoinHandle<()>,
}

#[derive(Default)]
struct Inner {
    /// Only the latest set matters when the sidebar changes during registration.
    pending: Option<HashSet<PathBuf>>,
    on_change: Option<ChangeHandler>,
    /// cwd -> resolved HEAD file path (`None` caches negative lookups outside git repos).
    head_path_by_cwd: HashMap<String, Option<PathBuf>>,
    /// HEAD path -> cached branch name.
    branch_by_head_path: HashMap<PathBuf, String>,
    /// HEAD path -> the repository's default branch (`origin/HEAD`), `None` without one.
    default_branch_by_head_path: HashMap<PathBuf, Option<String>>,
    /// Event path (raw and canonicalized) -> `head_path` key in the maps above.
    head_key_by_event_path: HashMap<PathBuf, PathBuf>,
}

/// A repository without `origin/HEAD` counts these as its default branch.
pub const CONVENTIONAL_DEFAULT_BRANCHES: [&str; 2] = ["main", "master"];

impl GitBranchMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fired whenever a watched HEAD changes on disk.
    pub fn set_on_change(&self, handler: impl Fn() + Send + Sync + 'static) {
        lock(&self.inner).on_change = Some(Arc::new(handler));
    }

    /// Current branch for a working directory; `None` when not in a git repo.
    pub fn branch(&self, cwd: &str) -> Option<String> {
        let mut inner = lock(&self.inner);
        inner.branch(cwd)
    }

    /// The branch a pane row names: the current one unless it is the
    /// repository's default, which most checkouts sit on most of the time.
    /// The default is what `origin/HEAD` points at; a repository without one
    /// counts `main` and `master`. A detached HEAD is always named.
    pub fn notable_branch(&self, cwd: &str) -> Option<String> {
        let mut inner = lock(&self.inner);
        let branch = inner.branch(cwd)?;
        let head_path = inner.head_path_by_cwd.get(cwd).cloned().flatten()?;
        let remote_default = match inner.default_branch_by_head_path.get(&head_path) {
            Some(cached) => cached.clone(),
            None => {
                let resolved = remote_default_branch(&head_path);
                inner.default_branch_by_head_path.insert(head_path, resolved.clone());
                resolved
            }
        };
        let is_default = match remote_default {
            Some(default) => default == branch,
            None => CONVENTIONAL_DEFAULT_BRANCHES.contains(&branch.as_str()),
        };
        (!is_default).then_some(branch)
    }

    /// Update the cache synchronously, then let the worker reconcile the watches.
    pub fn set_watched_paths(&self, paths: &[String]) {
        {
            let mut inner = lock(&self.inner);
            let mut needed = HashSet::new();
            let mut by_cwd = HashMap::new();
            for cwd in paths.iter().collect::<HashSet<_>>() {
                let head = match inner.head_path_by_cwd.get(cwd) {
                    Some(cached) => cached.clone(),
                    None => resolve_head_path(cwd),
                };
                if let Some(path) = &head {
                    needed.insert(path.clone());
                }
                by_cwd.insert(cwd.clone(), head);
            }
            inner.head_path_by_cwd = by_cwd;
            inner.branch_by_head_path.retain(|head, _| needed.contains(head));
            inner.default_branch_by_head_path.retain(|head, _| needed.contains(head));
            if needed.is_empty() && self.worker.get().is_none() && inner.pending.is_none() {
                return;
            }
            inner.pending = Some(needed);
        }
        let worker = self.worker.get_or_init(|| {
            let inner = Arc::downgrade(&self.inner);
            let (wake, requests) = mpsc::sync_channel(1);
            let thread = std::thread::spawn(move || watch_branches(inner, requests));
            WatchWorker { wake, _thread: thread }
        });
        // A full channel already has a wake queued for the latest set.
        let _ = worker.wake.try_send(());
    }
}

fn watch_branches(inner: Weak<Mutex<Inner>>, requests: mpsc::Receiver<()>) {
    let mut watcher: Option<RecommendedWatcher> = None;
    let mut watched_dirs: HashMap<PathBuf, HashSet<PathBuf>> = HashMap::new();
    while requests.recv().is_ok() {
        let Some(state) = inner.upgrade() else { return };
        let Some(needed) = lock(&state).pending.take() else { continue };
        drop(state);

        let mut needed_dirs: HashMap<PathBuf, HashSet<PathBuf>> = HashMap::new();
        for head in &needed {
            if !head.exists() {
                continue;
            }
            if let Some(dir) = head.parent() {
                needed_dirs.entry(dir.to_path_buf()).or_default().insert(head.clone());
            }
        }

        // Update the event-path lookup table used by the shared watcher callback.
        {
            let Some(state) = inner.upgrade() else { return };
            let mut guard = lock(&state);
            guard.head_key_by_event_path.clear();
            for head in needed_dirs.values().flat_map(|heads| heads.iter()) {
                guard.head_key_by_event_path.insert(head.clone(), head.clone());
                if let Ok(canon) = std::fs::canonicalize(head) {
                    guard.head_key_by_event_path.insert(canon, head.clone());
                }
                if let (Some(parent), Some(name)) = (head.parent(), head.file_name())
                    && let Ok(canon_parent) = std::fs::canonicalize(parent)
                {
                    guard.head_key_by_event_path.insert(canon_parent.join(name), head.clone());
                }
            }
        }

        if needed_dirs.is_empty() {
            watcher = None;
            watched_dirs.clear();
            continue;
        }

        let stale_dirs: Vec<PathBuf> =
            watched_dirs.keys().filter(|dir| !needed_dirs.contains_key(*dir)).cloned().collect();
        for dir in stale_dirs {
            if let Some(active) = watcher.as_mut() {
                let _ = active.unwatch(&dir);
            }
            watched_dirs.remove(&dir);
        }

        if watcher.is_none() {
            watcher = make_shared_watcher(inner.clone());
        }
        let Some(active) = watcher.as_mut() else {
            watched_dirs.clear();
            continue;
        };

        for (dir, heads) in needed_dirs {
            let Some(state) = inner.upgrade() else { return };
            if lock(&state).pending.is_some() {
                break;
            }
            drop(state);

            let newly_watched = if watched_dirs.contains_key(&dir) {
                false
            } else {
                if active.watch(&dir, RecursiveMode::NonRecursive).is_err() {
                    continue;
                }
                true
            };

            let prev_heads = watched_dirs.entry(dir).or_default();
            for head in heads {
                let is_new_head = prev_heads.insert(head.clone());
                if newly_watched || is_new_head {
                    let Some(state) = inner.upgrade() else { return };
                    // A checkout between the sidebar's first read and watch registration
                    // produces no event. Invalidate that first read and check for a change.
                    let (cached, handler) = {
                        let mut guard = lock(&state);
                        guard.default_branch_by_head_path.remove(&head);
                        (guard.branch_by_head_path.remove(&head), guard.on_change.clone())
                    };
                    if let (Some(cached), Some(handler)) = (cached, handler)
                        && parse_head(&head).as_ref() != Some(&cached)
                    {
                        handler();
                    }
                }
            }
        }
    }
}

impl Inner {
    fn branch(&mut self, cwd: &str) -> Option<String> {
        let head_path = match self.head_path_by_cwd.get(cwd) {
            Some(cached) => cached.clone()?,
            None => {
                let resolved = resolve_head_path(cwd);
                self.head_path_by_cwd.insert(cwd.to_owned(), resolved.clone());
                resolved?
            }
        };
        if let Some(cached) = self.branch_by_head_path.get(&head_path) {
            return Some(cached.clone());
        }
        let branch = parse_head(&head_path)?;
        self.branch_by_head_path.insert(head_path, branch.clone());
        Some(branch)
    }
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One shared watcher across every watched `.git` directory (watching each directory rather
/// than its HEAD file directly because git updates HEAD via atomic rename).
fn make_shared_watcher(inner: Weak<Mutex<Inner>>) -> Option<RecommendedWatcher> {
    notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        let Ok(event) = result else { return };
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        let Some(inner) = inner.upgrade() else { return };
        let handler = {
            let mut guard = lock(&inner);
            let mut matched = false;
            for path in &event.paths {
                let key = guard.head_key_by_event_path.get(path).cloned().or_else(|| {
                    std::fs::canonicalize(path)
                        .ok()
                        .and_then(|canon| guard.head_key_by_event_path.get(&canon).cloned())
                });
                if let Some(key) = key {
                    guard.branch_by_head_path.remove(&key);
                    // A checkout or `git remote set-head` comes with a HEAD change often
                    // enough; re-reading origin/HEAD then is cheap.
                    guard.default_branch_by_head_path.remove(&key);
                    matched = true;
                }
            }
            if !matched {
                return;
            }
            guard.on_change.clone()
        };
        if let Some(handler) = handler {
            handler();
        }
    })
    .ok()
}

/// `main` from `<common git dir>/refs/remotes/origin/HEAD`, which a clone
/// writes as `ref: refs/remotes/origin/main`. A linked worktree's git dir
/// names the common one in its `commondir` file.
pub fn remote_default_branch(head_path: &Path) -> Option<String> {
    let git_directory = head_path.parent()?;
    let mut common_directory = git_directory.to_path_buf();
    if let Ok(pointer) = std::fs::read_to_string(git_directory.join("commondir")) {
        let pointer = pointer.trim();
        common_directory = if Path::new(pointer).is_absolute() {
            PathBuf::from(pointer)
        } else {
            soprano_platform::paths::normalize(&git_directory.join(pointer))
        };
    }
    let contents = std::fs::read_to_string(common_directory.join("refs/remotes/origin/HEAD")).ok()?;
    let name = contents.trim().strip_prefix("ref: refs/remotes/origin/")?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// Walk up from `path` to the repo's HEAD file. Handles `.git`
/// directories and `.git` files containing a `gitdir:` pointer
/// (worktrees and submodules).
pub fn resolve_head_path(path: &str) -> Option<PathBuf> {
    let entry = find_git_entry(path)?;
    if entry.is_directory {
        return Some(entry.git_path.join("HEAD"));
    }
    let contents = std::fs::read_to_string(&entry.git_path).ok()?;
    let target = contents.trim().strip_prefix("gitdir:")?.trim();
    let git_directory = if Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else {
        soprano_platform::paths::normalize(&entry.working_tree.join(target))
    };
    Some(git_directory.join("HEAD"))
}

/// The working tree containing `path`: the nearest directory, `path`
/// itself included, that holds a `.git` directory or `gitdir:` file. A
/// linked worktree or submodule is its own root.
pub fn repository_root(path: &str) -> Option<PathBuf> {
    find_git_entry(path).map(|entry| entry.working_tree)
}

/// The shared git directory (`<repo>/.git`) for `path`: identical across the main working
/// tree and every linked worktree of the same repository, so two folders can be recognized
/// as belonging to the same git project.
pub fn common_git_dir(path: &str) -> Option<PathBuf> {
    let head = resolve_head_path(path)?;
    let git_directory = head.parent()?.to_path_buf();
    let mut common = git_directory.clone();
    if let Ok(pointer) = std::fs::read_to_string(git_directory.join("commondir")) {
        let pointer = pointer.trim();
        common = if Path::new(pointer).is_absolute() {
            PathBuf::from(pointer)
        } else {
            soprano_platform::paths::normalize(&git_directory.join(pointer))
        };
    }
    Some(std::fs::canonicalize(&common).unwrap_or(common))
}

/// Current branch (or detached 7-char sha) for `path`, without installing a file watcher.
pub fn current_branch(path: &str) -> Option<String> {
    let head = resolve_head_path(path)?;
    parse_head(&head)
}

struct GitEntry {
    working_tree: PathBuf,
    git_path: PathBuf,
    is_directory: bool,
}

fn find_git_entry(path: &str) -> Option<GitEntry> {
    let mut directory = standardize(path);
    loop {
        let git_path = directory.join(".git");
        if let Ok(metadata) = std::fs::metadata(&git_path) {
            return Some(GitEntry { working_tree: directory, git_path, is_directory: metadata.is_dir() });
        }
        if !directory.pop() {
            return None;
        }
    }
}

/// Tilde-expanded, absolute (against the current directory), with `.` and `..` removed;
/// symlinks are kept, like Foundation's `standardizedFileURL`.
pub fn standardize(path: &str) -> PathBuf {
    let expanded = soprano_platform::paths::expand_tilde(path);
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir().map(|cwd| cwd.join(&expanded)).unwrap_or(expanded)
    };
    soprano_platform::paths::normalize(&absolute)
}

/// "ref: refs/heads/main" -> "main"; detached HEAD -> 7-char sha prefix.
pub fn parse_head(head_path: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(head_path).ok()?;
    let line = contents.trim();
    if let Some(name) = line.strip_prefix("ref: refs/heads/") {
        return (!name.is_empty()).then(|| name.to_owned());
    }
    if line.starts_with("ref: ") {
        // Like Swift's `split(separator: "/").last`, which skips empty pieces.
        return line.split('/').rfind(|piece| !piece.is_empty()).map(str::to_owned);
    }
    if line.chars().count() < 7 {
        return None;
    }
    Some(line.chars().take(7).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A `.git` directory with just the files the monitor reads.
    fn make_repository(head: &str, origin_head: Option<&str>) -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("tempdir");
        let git = root.path().join(".git");
        std::fs::create_dir_all(git.join("refs/remotes/origin")).expect("mkdir");
        std::fs::write(git.join("HEAD"), format!("ref: refs/heads/{head}\n")).expect("HEAD");
        if let Some(origin_head) = origin_head {
            std::fs::write(
                git.join("refs/remotes/origin/HEAD"),
                format!("ref: refs/remotes/origin/{origin_head}\n"),
            )
            .expect("origin HEAD");
        }
        root
    }

    fn path(dir: &tempfile::TempDir) -> String {
        dir.path().to_string_lossy().into_owned()
    }

    #[test]
    fn the_branch_origin_names_as_its_default_is_not_notable() {
        let develop = make_repository("develop", Some("develop"));
        let main = make_repository("main", Some("develop"));
        let monitor = GitBranchMonitor::new();

        assert_eq!(monitor.notable_branch(&path(&develop)), None);
        assert_eq!(monitor.notable_branch(&path(&main)).as_deref(), Some("main"));
    }

    #[test]
    fn without_an_origin_main_and_master_count_as_the_default() {
        let main = make_repository("main", None);
        let master = make_repository("master", None);
        let feature = make_repository("feat/automations", None);
        let monitor = GitBranchMonitor::new();

        assert_eq!(monitor.notable_branch(&path(&main)), None);
        assert_eq!(monitor.notable_branch(&path(&master)), None);
        let sources = feature.path().join("Sources").to_string_lossy().into_owned();
        assert_eq!(monitor.notable_branch(&sources).as_deref(), Some("feat/automations"));
    }

    #[test]
    fn a_linked_worktree_reads_the_default_from_its_common_git_directory() {
        let repository = make_repository("main", Some("main"));
        let worktree_git = repository.path().join(".git/worktrees/feature");
        std::fs::create_dir_all(&worktree_git).expect("mkdir");
        std::fs::write(worktree_git.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        std::fs::write(worktree_git.join("commondir"), "../..\n").expect("commondir");
        let checkout = repository.path().join("checkout");
        std::fs::create_dir_all(&checkout).expect("mkdir");
        std::fs::write(checkout.join(".git"), format!("gitdir: {}\n", worktree_git.display()))
            .expect("gitdir");

        assert_eq!(GitBranchMonitor::new().notable_branch(&checkout.to_string_lossy()), None);
        assert_eq!(remote_default_branch(&worktree_git.join("HEAD")).as_deref(), Some("main"));
        assert_eq!(
            common_git_dir(&path(&repository)),
            common_git_dir(&checkout.to_string_lossy()),
            "main repo and linked worktree share the same common git dir"
        );
        assert_eq!(current_branch(&checkout.to_string_lossy()).as_deref(), Some("main"));
    }

    #[test]
    fn a_detached_head_is_always_named() {
        let repository = make_repository("main", Some("main"));
        std::fs::write(repository.path().join(".git/HEAD"), "4cb9594f00d1e3b0c0ffee0000000000000000aa\n")
            .expect("HEAD");

        assert_eq!(GitBranchMonitor::new().notable_branch(&path(&repository)).as_deref(), Some("4cb9594"));
    }

    #[test]
    fn a_folder_outside_any_repository_has_no_branch() {
        let monitor = GitBranchMonitor::new();
        assert_eq!(monitor.notable_branch("/"), None);
        assert_eq!(lock(&monitor.inner).head_path_by_cwd.get("/"), Some(&None));
    }

    #[test]
    fn a_head_change_on_disk_refreshes_the_branch_and_fires_on_change() {
        let repository = make_repository("main", None);
        let monitor = GitBranchMonitor::new();
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = fired.clone();
        monitor.set_on_change(move || flag.store(true, std::sync::atomic::Ordering::SeqCst));
        monitor.set_watched_paths(&[path(&repository)]);
        assert_eq!(monitor.branch(&path(&repository)).as_deref(), Some("main"));
        std::thread::sleep(Duration::from_millis(300));

        // git writes HEAD through a lock file and an atomic rename.
        let git = repository.path().join(".git");
        std::fs::write(git.join("HEAD.lock"), "ref: refs/heads/feature\n").expect("lock");
        std::fs::rename(git.join("HEAD.lock"), git.join("HEAD")).expect("rename");

        let deadline = Instant::now() + Duration::from_secs(10);
        while !fired.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(monitor.branch(&path(&repository)).as_deref(), Some("feature"));
    }

    #[test]
    fn a_symbolic_ref_ending_in_a_slash_names_its_last_nonempty_piece() {
        let repository = make_repository("main", None);
        let head = repository.path().join(".git/HEAD");
        std::fs::write(&head, "ref: refs/remotes/origin/\n").expect("HEAD");

        assert_eq!(parse_head(&head).as_deref(), Some("origin"));
    }

    /// HEAD changes racing watcher reconciliation must never hang: a watcher is never
    /// dropped while its callback waits on the monitor's lock.
    #[test]
    fn reconciling_watchers_while_head_changes_never_hangs() {
        let repository = make_repository("main", None);
        let repo_path = path(&repository);
        let git = repository.path().join(".git");
        let (done_sender, done) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let monitor = GitBranchMonitor::new();
            let changes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counter = changes.clone();
            monitor.set_on_change(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            });
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let writer_stop = stop.clone();
            let writer = std::thread::spawn(move || {
                let mut flip = false;
                while !writer_stop.load(std::sync::atomic::Ordering::SeqCst) {
                    flip = !flip;
                    let name = if flip { "feature" } else { "main" };
                    let _ = std::fs::write(git.join("HEAD.lock"), format!("ref: refs/heads/{name}\n"));
                    let _ = std::fs::rename(git.join("HEAD.lock"), git.join("HEAD"));
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
            for _ in 0..40 {
                monitor.set_watched_paths(std::slice::from_ref(&repo_path));
                std::thread::sleep(Duration::from_millis(10));
                monitor.set_watched_paths(&[]);
            }
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = writer.join();
            monitor.set_watched_paths(std::slice::from_ref(&repo_path));
            // Include teardown in the deadline even though the UI never waits for it.
            let worker = monitor.worker.into_inner().expect("watch worker");
            drop(worker.wake);
            worker._thread.join().expect("watcher stopped");
            let _ = done_sender.send(());
        });

        assert!(done.recv_timeout(Duration::from_secs(60)).is_ok(), "the branch monitor hung");
        let _ = worker.join();
    }
}
