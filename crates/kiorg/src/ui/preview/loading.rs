//! Loading state module for preview content
use crate::app::Kiorg;
use crate::config::colors::AppColors;
use crate::models::dir_entry::DirEntryMeta;
use crate::models::preview_content::{PreviewContent, PreviewReceiver};
use egui::RichText;
use std::cell::Cell;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

/// Render loading state
pub fn render(
    app: &mut Kiorg,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    path: &Path,
    receiver: PreviewReceiver,
    colors: &AppColors,
) {
    // Display loading indicator
    ui.vertical_centered(|ui| {
        ui.add_space(20.0);
        ui.spinner();
        ui.add_space(10.0);
        ui.label(
            RichText::new(format!(
                "Loading preview contents for {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ))
            .color(colors.fg),
        );
    });

    // Try to get a lock on the receiver
    let receiver = receiver.lock().expect("failed to obtain lock");
    // Try to receive the result without blocking
    if let Ok(result) = receiver.try_recv() {
        // Request a repaint to update the UI with the result
        ctx.request_repaint();
        // Update the preview content with the result
        app.preview_content = Some(match result {
            Ok(content) => content,
            Err(e) => PreviewContent::text(format!("Error loading file: {e}")),
        });
    }
}

fn set_loading(
    app: &mut Kiorg,
    path: std::path::PathBuf,
    receiver: PreviewReceiver,
    cancel: mpsc::Sender<()>,
) {
    if let Some(PreviewContent::Loading { cancel: prev, .. }) = &app.preview_content {
        let _ = prev.send(());
    }
    app.preview_content = Some(PreviewContent::Loading {
        path,
        receiver,
        cancel,
    });
}

/// Helper function to load preview content asynchronously
pub fn load_preview_async<F>(app: &mut Kiorg, entry: DirEntryMeta, processor: F)
where
    F: FnOnce(DirEntryMeta) -> Result<PreviewContent, String> + Send + 'static,
{
    let path = entry.path.clone();
    let (receiver, cancel) = create_preview_task(entry, processor);
    set_loading(app, path, receiver, cancel);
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
                if let Some(receiver) = &job.cancellation.receiver
                    && !matches!(
                        receiver.recv_timeout(Duration::from_millis(100)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    )
                {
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

pub fn load_mesh_preview_async<F>(app: &mut Kiorg, entry: DirEntryMeta, processor: F)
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

/// Create an async preview content loading task
pub fn create_preview_task<F>(
    entry: DirEntryMeta,
    processor: F,
) -> (PreviewReceiver, mpsc::Sender<()>)
where
    F: FnOnce(DirEntryMeta) -> Result<PreviewContent, String> + Send + 'static,
{
    // Create a channel for process result communication
    let (sender, receiver) = std::sync::mpsc::channel();
    // Create a channel for cancel signaling
    let (cancel_sender, cancel_receiver) = mpsc::channel();

    // Spawn a thread to process the file
    std::thread::spawn(move || {
        // Wait for debounce treshold
        match cancel_receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                // Cancel signal received or dropped, terminate early
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Timeout reached, proceed with processing
            }
        }
        let preview_result = processor(entry);
        let _ = sender.send(preview_result);
    });

    (Arc::new(Mutex::new(receiver)), cancel_sender)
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
