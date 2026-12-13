//! Registering a native watch and joining its threads on drop can both take seconds.
//! The caller only queues requests and cancels its own subscription to the results.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::FileSystemWatcher;
use crate::watcher::DEFAULT_LATENCY;

type Start<W> = Box<dyn FnOnce() -> Option<W> + Send>;

enum State<W> {
    Idle(Option<W>),
    /// While a watch is starting or stopping, keep only the latest replacement.
    Busy(Option<Start<W>>),
}

/// Starts and stops watchers off the UI thread, without keeping an extra worker
/// alive per open file. Each replacement should report to a fresh receiver.
pub struct BackgroundWatch<W: Send + 'static>(Arc<Mutex<State<W>>>);

impl<W: Send + 'static> Default for BackgroundWatch<W> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(State::Idle(None))))
    }
}

impl<W: Send + 'static> BackgroundWatch<W> {
    pub fn replace(&mut self, start: impl FnOnce() -> Option<W> + Send + 'static) {
        let mut state = self.0.lock().unwrap();
        let State::Idle(current) = &mut *state else {
            *state = State::Busy(Some(Box::new(start)));
            return;
        };
        let mut current = current.take();
        *state = State::Busy(None);
        let shared = self.0.clone();
        std::thread::spawn(move || {
            let mut next: Start<W> = Box::new(start);
            loop {
                // Both operations must run outside the lock.
                drop(current);
                current = next();
                let mut state = shared.lock().unwrap();
                if let State::Busy(Some(replacement)) = std::mem::replace(&mut *state, State::Busy(None)) {
                    next = replacement;
                } else {
                    *state = State::Idle(current);
                    return;
                }
            }
        });
    }

    pub fn stop(&mut self) {
        if !matches!(*self.0.lock().unwrap(), State::Idle(None)) {
            self.replace(|| None);
        }
    }
}

impl<W: Send + 'static> Drop for BackgroundWatch<W> {
    fn drop(&mut self) {
        self.stop();
    }
}

impl BackgroundWatch<FileSystemWatcher> {
    pub fn watch_tree(
        &mut self,
        paths: Vec<PathBuf>,
        handler: impl Fn(Vec<PathBuf>, bool) + Clone + Send + 'static,
    ) {
        self.replace(move || {
            let watcher = FileSystemWatcher::new(paths, DEFAULT_LATENCY, handler.clone());
            // The first read may predate registration. Reconcile changes in that gap.
            if watcher.is_some() {
                handler(Vec::new(), true);
            }
            watcher
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    struct Watch(mpsc::Sender<thread::ThreadId>);

    impl Drop for Watch {
        fn drop(&mut self) {
            self.0.send(thread::current().id()).unwrap();
        }
    }

    #[test]
    fn slow_registration_skips_superseded_watches_and_tears_down_off_the_caller() {
        let caller = thread::current().id();
        let (ready, started) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (dropped, finished) = mpsc::channel();
        let timeout = Duration::from_secs(5);
        let mut watch = BackgroundWatch::default();
        let first = dropped.clone();
        watch.replace(move || {
            ready.send(thread::current().id()).unwrap();
            wait.recv_timeout(timeout).unwrap();
            Some(Watch(first))
        });
        assert_ne!(started.recv_timeout(timeout).unwrap(), caller);
        watch.replace(|| panic!("superseded"));
        let (last, registered) = mpsc::channel();
        watch.replace(move || {
            last.send(()).unwrap();
            Some(Watch(dropped))
        });
        release.send(()).unwrap();
        registered.recv_timeout(timeout).unwrap();
        assert_ne!(finished.recv_timeout(timeout).unwrap(), caller);
        drop(watch);
        assert_ne!(finished.recv_timeout(timeout).unwrap(), caller);
    }
}
