//! App state that is not configuration: saved workspaces, window geometry, sidebar widths,
//! account choices. The Swift app kept these in `UserDefaults` under `soprano-*` keys; here they
//! live in one JSON object, `<data dir>/state.json`, under the same keys.
//!
//! Types that persist state take a `StateStore` (`StateStore::in_memory()` in tests), the way
//! the Swift types took an injectable `UserDefaults`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::{AppIdentity, paths};

/// Coalesces rapid bursts of state mutations (e.g. window resize, tab switches) into one
/// atomic write to `state.json` on a background thread.
const FLUSH_DEBOUNCE: Duration = Duration::from_millis(150);

/// A shared handle to one state file; clones see the same values.
#[derive(Clone)]
pub struct StateStore {
    handle: Arc<StoreHandle>,
}

/// Separate ref-counted guard so dropping the last `StateStore` handle synchronously flushes
/// pending mutations and stops the background writer thread (which holds `Arc<Shared>`).
struct StoreHandle {
    shared: Arc<Shared>,
}

impl Drop for StoreHandle {
    fn drop(&mut self) {
        self.shared.shutdown_and_flush();
    }
}

struct Shared {
    state: Mutex<Inner>,
    cond: Condvar,
    /// Serializes disk writes so a synchronous [`StateStore::flush`] and the background writer
    /// never race on the sibling temp file or overwrite newer data with an older snapshot.
    write_lock: Mutex<()>,
}

struct Inner {
    path: Option<PathBuf>,
    values: Map<String, Value>,
    generation: u64,
    flushed_generation: u64,
    dirty_since: Option<Instant>,
    writer_spawned: bool,
    closed: bool,
}

impl StateStore {
    /// The running app's store. On the first start of a Mac that ran the Swift build, it is
    /// seeded from that build's `UserDefaults` domain so workspaces and choices carry over.
    pub fn for_app(identity: &AppIdentity) -> Self {
        let path = paths::data_dir(identity).join("state.json");
        let fresh = !path.exists();
        let store = Self::open(path);
        if fresh {
            #[cfg(target_os = "macos")]
            store.import_user_defaults(&identity.id);
        }
        store
    }

    /// A store backed by `path`. A missing file is an empty store; an unreadable one is
    /// moved aside to `state.json.corrupt` so a bad write never wedges the app.
    pub fn open(path: PathBuf) -> Self {
        let values = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(Value::Object(map)) => map,
                _ => {
                    let _ = std::fs::rename(&path, path.with_extension("json.corrupt"));
                    Map::new()
                }
            },
            Err(_) => Map::new(),
        };
        Self::from_inner(Inner {
            path: Some(path),
            values,
            generation: 0,
            flushed_generation: 0,
            dirty_since: None,
            writer_spawned: false,
            closed: false,
        })
    }

    /// A store that never touches disk.
    pub fn in_memory() -> Self {
        Self::from_inner(Inner {
            path: None,
            values: Map::new(),
            generation: 0,
            flushed_generation: 0,
            dirty_since: None,
            writer_spawned: false,
            closed: false,
        })
    }

    fn from_inner(inner: Inner) -> Self {
        let shared =
            Arc::new(Shared { state: Mutex::new(inner), cond: Condvar::new(), write_lock: Mutex::new(()) });
        Self { handle: Arc::new(StoreHandle { shared }) }
    }

    pub fn path(&self) -> Option<PathBuf> {
        self.handle.shared.state.lock().unwrap_or_else(|p| p.into_inner()).path.clone()
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let value = self.get_raw(key)?;
        serde_json::from_value(value).ok()
    }

    pub fn get_raw(&self, key: &str) -> Option<Value> {
        self.handle.shared.state.lock().unwrap_or_else(|p| p.into_inner()).values.get(key).cloned()
    }

    pub fn contains(&self, key: &str) -> bool {
        self.handle.shared.state.lock().unwrap_or_else(|p| p.into_inner()).values.contains_key(key)
    }

    /// Stores `value` under `key` and schedules a debounced write to disk. A value that fails
    /// to serialize is a programming error and is dropped (with the key left unchanged) rather
    /// than panicking.
    pub fn set<T: Serialize + ?Sized>(&self, key: &str, value: &T) {
        let Ok(value) = serde_json::to_value(value) else { return };
        self.set_raw(key, value);
    }

    pub fn set_raw(&self, key: &str, value: Value) {
        let should_spawn = {
            let mut inner = self.handle.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            if inner.values.get(key) == Some(&value) {
                return;
            }
            inner.values.insert(key.to_owned(), value);
            inner.mark_dirty(&self.handle.shared.cond)
        };
        if should_spawn {
            self.handle.shared.spawn_writer();
        }
    }

    pub fn remove(&self, key: &str) {
        let should_spawn = {
            let mut inner = self.handle.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            if inner.values.remove(key).is_none() {
                return;
            }
            inner.mark_dirty(&self.handle.shared.cond)
        };
        if should_spawn {
            self.handle.shared.spawn_writer();
        }
    }

    /// Synchronously writes any pending dirty mutations to disk right now.
    pub fn flush(&self) {
        self.handle.shared.flush_to_disk();
    }

    /// Copies the Swift build's `soprano-*` preferences into this store. `UserDefaults`
    /// holds Codable values as JSON `Data`; those are decoded, plain values copied as-is.
    /// Keys whose meaning changed are stored under a new name (see [`LEGACY_KEY_RENAMES`]).
    #[cfg(target_os = "macos")]
    fn import_user_defaults(&self, domain: &str) {
        let plist_path = paths::home_dir().join("Library/Preferences").join(format!("{domain}.plist"));
        let Ok(plist::Value::Dictionary(dict)) = plist::Value::from_file(&plist_path) else { return };
        let mut changed = false;
        {
            let mut inner = self.handle.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            for (key, value) in dict {
                if !key.starts_with("soprano-") {
                    continue;
                }
                if let Some(json) = legacy_value(value) {
                    inner.values.insert(imported_key(key), json);
                    changed = true;
                }
            }
            if changed {
                inner.generation = inner.generation.wrapping_add(1);
                inner.dirty_since.get_or_insert_with(Instant::now);
            }
        }
        if changed {
            self.flush();
        }
    }
}

/// Swift keys whose stored value the Rust app reads differently, mapped to the key the import
/// stores them under. The window frame was an AppKit rectangle (origin bottom-left, y up); the
/// app converts it from this key once and saves it in its own coordinates.
pub const LEGACY_KEY_RENAMES: &[(&str, &str)] =
    &[("soprano-main-window-frame-v2", "soprano-main-window-frame-v2-appkit")];

#[cfg(target_os = "macos")]
fn imported_key(key: String) -> String {
    LEGACY_KEY_RENAMES.iter().find(|(from, _)| *from == key).map(|(_, to)| (*to).to_owned()).unwrap_or(key)
}

#[cfg(target_os = "macos")]
fn legacy_value(value: plist::Value) -> Option<Value> {
    Some(match value {
        plist::Value::Data(bytes) => serde_json::from_slice(&bytes).ok()?,
        plist::Value::String(s) => Value::String(s),
        plist::Value::Boolean(b) => Value::Bool(b),
        plist::Value::Integer(i) => {
            i.as_signed().map(Value::from).or_else(|| i.as_unsigned().map(Value::from))?
        }
        plist::Value::Real(r) => serde_json::Number::from_f64(r).map(Value::Number)?,
        plist::Value::Array(items) => Value::Array(items.into_iter().filter_map(legacy_value).collect()),
        plist::Value::Dictionary(dict) => {
            Value::Object(dict.into_iter().filter_map(|(k, v)| Some((k, legacy_value(v)?))).collect())
        }
        _ => return None,
    })
}

impl Inner {
    /// Marks the store dirty, wakes the background writer, and returns whether the caller
    /// needs to spawn the writer thread.
    fn mark_dirty(&mut self, cond: &Condvar) -> bool {
        if self.path.is_none() {
            return false;
        }
        self.generation = self.generation.wrapping_add(1);
        self.dirty_since.get_or_insert_with(Instant::now);
        cond.notify_one();
        if !self.writer_spawned && !self.closed {
            self.writer_spawned = true;
            true
        } else {
            false
        }
    }
}

enum WriterAction {
    Flush,
    Exit,
}

impl Shared {
    fn spawn_writer(self: &Arc<Self>) {
        let shared = Arc::clone(self);
        if std::thread::Builder::new()
            .name("soprano-state-writer".into())
            .spawn(move || writer_loop(shared))
            .is_err()
        {
            // Fall back to a synchronous write if spawning a background thread fails.
            self.state.lock().unwrap_or_else(|p| p.into_inner()).writer_spawned = false;
            self.flush_to_disk();
        }
    }

    fn flush_to_disk(&self) {
        let _write_guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let snapshot = {
            let mut inner = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let Some(path) = inner.path.clone() else { return };
            if inner.generation == inner.flushed_generation {
                return;
            }
            let generation = inner.generation;
            let values = inner.values.clone();
            inner.dirty_since = None;
            (path, generation, values)
        };
        let (path, generation, values) = snapshot;
        if let Ok(bytes) = serde_json::to_vec_pretty(&values) {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = write_atomically(&path, &bytes);
        }
        let mut inner = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if generation != inner.flushed_generation
            && generation.wrapping_sub(inner.flushed_generation) < (u64::MAX / 2)
        {
            inner.flushed_generation = generation;
        }
    }

    fn shutdown_and_flush(&self) {
        {
            let mut inner = self.state.lock().unwrap_or_else(|p| p.into_inner());
            inner.closed = true;
            self.cond.notify_all();
        }
        self.flush_to_disk();
    }
}

fn writer_loop(shared: Arc<Shared>) {
    loop {
        let action = {
            let mut inner = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if inner.closed {
                    break WriterAction::Exit;
                }
                if inner.generation == inner.flushed_generation {
                    inner = shared.cond.wait(inner).unwrap_or_else(|p| p.into_inner());
                    continue;
                }
                let deadline = inner.dirty_since.unwrap_or_else(Instant::now) + FLUSH_DEBOUNCE;
                let now = Instant::now();
                if now >= deadline {
                    break WriterAction::Flush;
                }
                let (next, _) =
                    shared.cond.wait_timeout(inner, deadline - now).unwrap_or_else(|p| p.into_inner());
                inner = next;
            }
        };
        match action {
            WriterAction::Flush => shared.flush_to_disk(),
            WriterAction::Exit => break,
        }
    }
}

/// Writes `bytes` to a sibling temp file and renames it over `path`, so readers never see a
/// half-written file. The folder must exist (a save into a deleted folder fails, as Foundation's
/// atomic write does); the temp file is removed when the write or rename fails.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_survive_reopening_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let store = StateStore::open(path.clone());
        store.set("soprano-sidebar-visible", &false);
        store.set("soprano-sessions", &vec!["a", "b"]);
        drop(store);
        let reopened = StateStore::open(path);
        assert_eq!(reopened.get::<bool>("soprano-sidebar-visible"), Some(false));
        assert_eq!(reopened.get::<Vec<String>>("soprano-sessions"), Some(vec!["a".into(), "b".into()]));
    }

    #[test]
    fn a_corrupt_file_is_moved_aside_and_the_store_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(&path, b"{not json").unwrap();
        let store = StateStore::open(path.clone());
        assert!(store.get_raw("anything").is_none());
        assert!(dir.path().join("state.json.corrupt").exists());
    }

    #[test]
    fn clones_share_values_and_removal_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let store = StateStore::open(path.clone());
        let clone = store.clone();
        store.set("k", &1);
        assert_eq!(clone.get::<i32>("k"), Some(1));
        clone.remove("k");
        clone.flush();
        assert!(StateStore::open(path).get_raw("k").is_none());
    }

    #[test]
    fn mutations_are_coalesced_and_flushed_asynchronously_on_background_thread() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let store = StateStore::open(path.clone());
        store.set("first", &1);
        store.set("second", &2);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(bytes) = std::fs::read(&path)
                && let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes)
                && map.get("second") == Some(&Value::from(2))
            {
                assert_eq!(map.get("first"), Some(&Value::from(1)));
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("debounced StateStore write did not land on disk in time");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_swift_window_frame_is_imported_under_its_appkit_key_and_other_keys_keep_their_names() {
        assert_eq!(
            imported_key("soprano-main-window-frame-v2".into()),
            "soprano-main-window-frame-v2-appkit"
        );
        assert_eq!(imported_key("soprano-sessions".into()), "soprano-sessions");
    }

    #[test]
    fn a_failed_atomic_write_leaves_no_temp_file_and_needs_an_existing_folder() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("gone").join("file.txt");
        assert!(write_atomically(&missing, b"x").is_err());
        assert!(!dir.path().join("gone").exists());
    }
}
