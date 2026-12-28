//! Loading state module for preview content
use crate::app::Kiorg;
use crate::models::dir_entry::DirEntryMeta;
use crate::models::preview_content::{PreviewContent, PreviewReceiver};
use std::cell::Cell;
use std::io::Read;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

const IDLE_DEBOUNCE_THRESHOLD: Duration = Duration::from_millis(150);
const RAPID_DEBOUNCE: Duration = Duration::from_millis(70);

/// A preview load deferred on the UI thread until its adaptive debounce deadline elapses.
/// Storing this on `Kiorg` avoids spawning OS threads or queueing mesh jobs during rapid scrolling.
pub struct PendingPreview {
    run_after: Instant,
    start: Box<dyn FnOnce(&mut Kiorg)>,
}

/// Records a selection change so adaptive debouncing observes all navigation activity
/// (including cache hits and empty files), setting `next_run_after` for any async load.
pub(crate) fn record_selection(
    last_dispatch: &mut Option<Instant>,
    next_run_after: &mut Option<Instant>,
) {
    let now = Instant::now();
    *next_run_after = match *last_dispatch {
        Some(prev) if now.duration_since(prev) < IDLE_DEBOUNCE_THRESHOLD => {
            Some(now + RAPID_DEBOUNCE)
        }
        _ => None,
    };
    *last_dispatch = Some(now);
}

fn set_loading(
    app: &mut Kiorg,
    path: std::path::PathBuf,
    receiver: PreviewReceiver,
    cancel: mpsc::Sender<()>,
) {
    app.pending_preview = None;
    if let Some(PreviewContent::Loading { cancel: prev, .. }) = &app.preview_content {
        let _ = prev.send(());
    }
    app.preview_content = Some(PreviewContent::Loading {
        path,
        receiver,
        cancel,
    });
}

/// Fire a pending debounced preview once its deadline elapses, or schedule a repaint for it.
pub fn poll_pending_preview(app: &mut Kiorg, ctx: &egui::Context) {
    let Some(remaining) = app
        .pending_preview
        .as_ref()
        .map(|p| p.run_after.saturating_duration_since(Instant::now()))
    else {
        return;
    };
    if remaining.is_zero() {
        if let Some(pending) = app.pending_preview.take() {
            (pending.start)(app);
        }
    } else {
        ctx.request_repaint_after(remaining);
    }
}

fn schedule_preview(
    app: &mut Kiorg,
    path: std::path::PathBuf,
    start: impl FnOnce(&mut Kiorg) + 'static,
) {
    if let Some(deadline) = app.next_preview_run_after.take() {
        let (_tx, rx) = mpsc::channel();
        let (cancel, _cancel_rx) = mpsc::channel();
        set_loading(app, path, Arc::new(Mutex::new(rx)), cancel);
        app.pending_preview = Some(PendingPreview {
            run_after: deadline,
            start: Box::new(start),
        });
    } else {
        start(app);
    }
}

fn spawn_preview_task<F>(app: &mut Kiorg, entry: DirEntryMeta, processor: F)
where
    F: FnOnce(DirEntryMeta) -> Result<PreviewContent, String> + Send + 'static,
{
    let path = entry.path.clone();
    let (sender, receiver) = mpsc::channel();
    let (cancel, cancel_receiver) = mpsc::channel();
    std::thread::spawn(move || {
        if !matches!(cancel_receiver.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            return;
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| processor(entry)))
            .unwrap_or_else(|_| Err("preview worker panicked".into()));
        let _ = sender.send(result);
    });
    set_loading(app, path, Arc::new(Mutex::new(receiver)), cancel);
}

/// Helper function to load preview content asynchronously with UI-side adaptive debouncing.
pub fn load_preview_async<F>(app: &mut Kiorg, entry: DirEntryMeta, processor: F)
where
    F: FnOnce(DirEntryMeta) -> Result<PreviewContent, String> + Send + 'static,
{
    let path = entry.path.clone();
    schedule_preview(app, path, move |app| {
        spawn_preview_task(app, entry, processor);
    });
}

#[derive(Default)]
pub struct MeshCancellation {
    receiver: Option<mpsc::Receiver<()>>,
    cancelled: Cell<bool>,
}

impl MeshCancellation {
    pub fn check(&self) -> Result<(), String> {
        if !self.cancelled.get()
            && let Some(receiver) = &self.receiver
            && !matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty))
        {
            self.cancelled.set(true);
        }
        if self.cancelled.get() {
            Err("mesh preview cancelled".into())
        } else {
            Ok(())
        }
    }

    /// Read at most `limit` bytes, checking cancellation between chunks.
    /// Returns `Ok(None)` if the stream exceeds `limit`.
    pub fn read_bounded(&self, reader: impl Read, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
        let mut bytes = Vec::new();
        let mut reader = reader.take(limit.saturating_add(1));
        let mut chunk = [0u8; 8192];
        loop {
            self.check().map_err(std::io::Error::other)?;
            let n = reader.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..n]);
        }
        Ok((bytes.len() as u64 <= limit).then_some(bytes))
    }

    #[cfg(test)]
    pub(crate) fn test_pair() -> (mpsc::Sender<()>, Self) {
        let (sender, receiver) = mpsc::channel();
        (
            sender,
            Self {
                receiver: Some(receiver),
                cancelled: Cell::new(false),
            },
        )
    }
}

type MeshProcessor =
    Box<dyn FnOnce(DirEntryMeta, &MeshCancellation) -> Result<PreviewContent, String> + Send>;

struct MeshJob {
    entry: DirEntryMeta,
    processor: MeshProcessor,
    sender: mpsc::Sender<Result<PreviewContent, String>>,
    cancellation: MeshCancellation,
}

fn mesh_sender() -> &'static Mutex<mpsc::SyncSender<MeshJob>> {
    static SENDER: OnceLock<Mutex<mpsc::SyncSender<MeshJob>>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<MeshJob>(64);
        std::thread::spawn(move || {
            for job in rx {
                if job.cancellation.check().is_err() {
                    let _ = job.sender.send(Err("mesh preview cancelled".into()));
                    continue;
                }
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    (job.processor)(job.entry, &job.cancellation)
                }))
                .unwrap_or_else(|_| Err("mesh preview worker panicked".into()));
                let _ = job.sender.send(result);
            }
        });
        Mutex::new(tx)
    })
}

fn enqueue_mesh_preview<F>(app: &mut Kiorg, entry: DirEntryMeta, processor: F)
where
    F: FnOnce(DirEntryMeta, &MeshCancellation) -> Result<PreviewContent, String> + Send + 'static,
{
    let path = entry.path.clone();
    let (sender, receiver) = mpsc::channel();
    let (cancel, cancel_receiver) = mpsc::channel();
    let job = MeshJob {
        entry,
        processor: Box::new(processor),
        sender,
        cancellation: MeshCancellation {
            receiver: Some(cancel_receiver),
            cancelled: Cell::new(false),
        },
    };
    if let Err(mpsc::TrySendError::Full(job) | mpsc::TrySendError::Disconnected(job)) =
        mesh_sender()
            .lock()
            .expect("mesh queue lock poisoned")
            .try_send(job)
    {
        let _ = job.sender.send(Err("mesh preview queue is full".into()));
    }
    set_loading(app, path, Arc::new(Mutex::new(receiver)), cancel);
}

pub fn load_mesh_preview_async<F>(app: &mut Kiorg, entry: DirEntryMeta, processor: F)
where
    F: FnOnce(DirEntryMeta, &MeshCancellation) -> Result<PreviewContent, String> + Send + 'static,
{
    let path = entry.path.clone();
    schedule_preview(app, path, move |app| {
        enqueue_mesh_preview(app, entry, processor);
    });
}

/// Type alias for the return type of popup loading tasks
pub type PopupLoadTask<T> = (
    Arc<Mutex<mpsc::Receiver<Result<T, String>>>>,
    mpsc::Sender<()>,
);

/// Generic function to create an async loading task for popup viewers
/// No debouncing since popups are explicitly triggered by user action
pub fn create_load_popup_meta_task<T, F>(entry: DirEntryMeta, processor: F) -> PopupLoadTask<T>
where
    T: Send + 'static,
    F: FnOnce(DirEntryMeta) -> Result<T, String> + Send + 'static,
{
    let (sender, receiver) = std::sync::mpsc::channel();
    let (cancel_sender, cancel_receiver) = mpsc::channel();

    std::thread::spawn(move || {
        // Check for cancellation before processing
        if cancel_receiver.try_recv().is_ok() {
            return;
        }
        let _ = sender.send(processor(entry));
    });

    (Arc::new(Mutex::new(receiver)), cancel_sender)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn submit(
        processor: MeshProcessor,
    ) -> (
        mpsc::Sender<()>,
        mpsc::Receiver<Result<PreviewContent, String>>,
    ) {
        let (sender, receiver) = mpsc::channel();
        let (cancel, cancellation) = MeshCancellation::test_pair();
        mesh_sender()
            .lock()
            .unwrap()
            .try_send(MeshJob {
                entry: DirEntryMeta {
                    path: "test.stl".into(),
                    modified: UNIX_EPOCH,
                },
                processor,
                sender,
                cancellation,
            })
            .unwrap();
        (cancel, receiver)
    }

    #[test]
    fn mesh_worker_serializes_cancels_and_recovers_from_panics() {
        let timeout = Duration::from_secs(3);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (cancel_first, first_rx) = submit(Box::new(move |_, cancel| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            cancel.check()?;
            Ok(PreviewContent::text("first"))
        }));
        started_rx.recv_timeout(timeout).unwrap();

        let (cancel_second, second_rx) =
            submit(Box::new(|_, _| Ok(PreviewContent::text("second"))));
        cancel_second.send(()).unwrap();
        let (third_tx, third_rx_start) = mpsc::channel();
        let (_cancel_third, third_rx) = submit(Box::new(move |_, _| {
            third_tx.send(()).unwrap();
            Ok(PreviewContent::text("third"))
        }));
        assert!(
            third_rx_start
                .recv_timeout(Duration::from_millis(150))
                .is_err()
        );

        cancel_first.send(()).unwrap();
        release_tx.send(()).unwrap();
        assert!(
            first_rx
                .recv_timeout(timeout)
                .unwrap()
                .unwrap_err()
                .contains("cancelled")
        );
        assert!(
            second_rx
                .recv_timeout(timeout)
                .unwrap()
                .unwrap_err()
                .contains("cancelled")
        );
        assert!(third_rx.recv_timeout(timeout).unwrap().is_ok());

        let (_c, panic_rx) = submit(Box::new(|_, _| panic!("test panic")));
        assert!(
            panic_rx
                .recv_timeout(timeout)
                .unwrap()
                .unwrap_err()
                .contains("panicked")
        );
        let (_c, next_rx) = submit(Box::new(|_, _| Ok(PreviewContent::text("next"))));
        assert!(next_rx.recv_timeout(timeout).unwrap().is_ok());
    }
}
