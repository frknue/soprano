//! One event stream per root. Replacing the task cancels delivery from the previous
//! root immediately, including any queued batches.

use std::path::PathBuf;

use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use gpui::{Context, Task};
use soprano_files::watcher::POLL_INTERVAL;
use soprano_files::{BackgroundWatch, FileSystemWatcher};

#[derive(Default)]
pub(super) struct PanelWatcher {
    delivery: Option<Task<()>>,
    watch: BackgroundWatch<FileSystemWatcher>,
}

impl PanelWatcher {
    pub fn start<T: 'static>(
        &mut self,
        paths: Vec<PathBuf>,
        cx: &mut Context<T>,
        handle: fn(&mut T, &[PathBuf], bool, &mut Context<T>),
    ) {
        let (sender, mut receiver) = unbounded::<(Vec<PathBuf>, bool)>();
        self.watch.watch_tree(paths, move |paths, rescan| {
            let _ = sender.unbounded_send((paths, rescan));
        });
        // Native registration itself can be slower than polling. Keep the visible
        // panel current until the first batch (including the registration rescan).
        let mut pending = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                if this.update(cx, |this, cx| handle(this, &[], true, cx)).is_err() {
                    break;
                }
            }
        }));
        self.delivery = Some(cx.spawn(async move |this, cx| {
            while let Some((paths, rescan)) = receiver.next().await {
                pending.take();
                if this.update(cx, |this, cx| handle(this, &paths, rescan, cx)).is_err() {
                    break;
                }
            }
        }));
    }

    pub fn stop(&mut self) {
        self.delivery = None;
        self.watch.stop();
    }
}
