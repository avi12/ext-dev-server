//! Programs built beside the extension (`[[sidecars]]`), such as a native messaging host. Each one
//! watches its own files on its own debounce and runs its command from the project root, its output
//! prefixed with its name. The `binaries` it writes are first moved out of its way, since one a
//! browser is running can't be overwritten. One run at a time: edits made during a run queue exactly one more. Once
//! the command succeeds, its `after` script runs in the extension's background. Nothing here waits
//! on the extension's rebuilds or holds them up.

mod binaries;
mod glob;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dev_hot::changes::watcher::{self, ChangeBatch, WatchConfig};
use dev_hot::driver::BrowserDriver;
use dev_hot::types::RelPath;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use self::glob::{is_watched, watch_root};
use crate::error::Result;
use crate::launcher::log::{log_event, log_output};
use crate::launcher::WATCH_POLL_INTERVAL;
use crate::process::Invocation;
use crate::project::SidecarSettings;

/// One run of a sidecar's command.
trait Job: Send {
    fn run(&mut self) -> impl Future<Output = ()> + Send;
}

/// Whether any of `batches` touches the watched entries.
fn is_any_watched(entries: &[String], batches: &[ChangeBatch]) -> bool {
    batches
        .iter()
        .flat_map(|batch| &batch.events)
        .any(|event| is_watched(entries, event.path.as_str()))
}

/// Runs `job` for every batch that touches `entries`, one run at a time: the batches that arrive
/// during a run make one more run, however many there are. Stops on `shutdown`, which also stops
/// a run under way, or once the watcher does.
async fn serve(
    mut batches: mpsc::Receiver<ChangeBatch>,
    entries: &[String],
    mut job: impl Job,
    shutdown: CancellationToken,
) {
    loop {
        let batch = tokio::select! {
            () = shutdown.cancelled() => return,
            batch = batches.recv() => batch,
        };
        let Some(batch) = batch else {
            return;
        };
        if !is_any_watched(entries, &[batch]) {
            continue;
        }
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = job.run() => {}
            }
            let queued: Vec<ChangeBatch> = std::iter::from_fn(|| batches.try_recv().ok()).collect();
            if !is_any_watched(entries, &queued) {
                break;
            }
        }
    }
}

/// A sidecar's command, then its `after` script in the extension's background.
struct CommandJob<D> {
    settings: SidecarSettings,
    project_root: PathBuf,
    driver: D,
}

impl<D: BrowserDriver> CommandJob<D> {
    fn log(&self, message: &str) {
        log_event(&format!("[{}] {message}", self.settings.name));
    }

    async fn tell_background(&self) {
        let Some(after) = &self.settings.after else {
            return;
        };
        match self.driver.evaluate_in_background(after).await {
            Ok(Some(_value)) => self.log("Ran its after script in the background"),
            Ok(None) => self.log("The background was out of reach - its after script did not run"),
            Err(error) => self.log(&format!(
                "Its after script failed in the background: {error}"
            )),
        }
    }
}

impl<D: BrowserDriver> Job for CommandJob<D> {
    async fn run(&mut self) {
        let Some((program, args)) = self.settings.command.split_first() else {
            self.log("Has no command to run");
            return;
        };
        self.log(&format!(
            "Change detected - running {}",
            self.settings.command.join(" ")
        ));
        for (binary, error) in binaries::release(&self.project_root, &self.settings.binaries).await
        {
            self.log(&format!("{binary} stays in the command's way: {error}"));
        }
        let started = Instant::now();
        let prefix = format!("[{}]", self.settings.name);
        let outcome = Invocation::new(program)
            .args(args)
            .current_directory(&self.project_root)
            .run_streamed(|line| log_output(&format!("{prefix} {line}")))
            .await;
        let seconds = started.elapsed().as_secs_f32();
        match outcome {
            Ok(true) => {
                self.log(&format!("Done ({seconds:.1}s)"));
                self.tell_background().await;
            }
            Ok(false) => self.log(&format!("Failed ({seconds:.1}s)")),
            Err(error) => self.log(&error.to_string()),
        }
    }
}

/// Whether none of a sidecar's watch roots exists under `project_root`.
fn is_absent(project_root: &Path, settings: &SidecarSettings) -> bool {
    settings
        .watch
        .iter()
        .all(|entry| !project_root.join(watch_root(entry)).exists())
}

/// Starts every sidecar of the project; each runs until `shutdown`. An optional one whose files the
/// project lacks is skipped.
pub(super) fn spawn_all<D: BrowserDriver + Clone + 'static>(
    project_root: &Path,
    sidecars: &[SidecarSettings],
    driver: &D,
    shutdown: &CancellationToken,
) -> Result<()> {
    for settings in sidecars {
        let is_skipped = settings.is_optional && is_absent(project_root, settings);
        if is_skipped {
            continue;
        }
        let config = WatchConfig {
            root: project_root.to_path_buf(),
            paths: settings
                .watch
                .iter()
                .map(|entry| RelPath::new(watch_root(entry)))
                .collect(),
            poll_interval: WATCH_POLL_INTERVAL,
            debounce: Duration::from_millis(settings.debounce_ms),
        };
        let batches = watcher::spawn(config, shutdown.clone())?;
        log_event(&format!(
            "[{}] Watching {}",
            settings.name,
            settings.watch.join(", ")
        ));
        let job = CommandJob {
            settings: settings.clone(),
            project_root: project_root.to_path_buf(),
            driver: driver.clone(),
        };
        let entries = settings.watch.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move { serve(batches, &entries, job, shutdown).await });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use dev_hot::changes::watcher::{ChangeEvent, ChangeKind};

    use crate::launcher::sidecar::*;

    /// Counts its runs, each held until the test lets it finish.
    struct HeldJob {
        runs: Arc<AtomicUsize>,
        finish: mpsc::UnboundedReceiver<()>,
    }

    impl Job for HeldJob {
        async fn run(&mut self) {
            self.runs.fetch_add(1, Ordering::SeqCst);
            self.finish.recv().await;
        }
    }

    fn batch_of(path: &str) -> ChangeBatch {
        ChangeBatch {
            events: vec![ChangeEvent {
                path: RelPath::new(path),
                kind: ChangeKind::Modified,
            }],
        }
    }

    async fn until_runs(runs: &AtomicUsize, count: usize) {
        loop {
            let is_short = runs.load(Ordering::SeqCst) < count;
            if !is_short {
                break;
            }
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn changes_during_a_run_queue_exactly_one_more() {
        let (sender, batches) = mpsc::channel(watcher::BATCH_CHANNEL_CAPACITY);
        let (finisher, finish) = mpsc::unbounded_channel();
        let runs = Arc::new(AtomicUsize::new(0));
        let job = HeldJob {
            runs: Arc::clone(&runs),
            finish,
        };
        let entries = vec!["companion".to_owned()];
        let serving = tokio::spawn(async move {
            serve(batches, &entries, job, CancellationToken::new()).await;
        });
        sender.send(batch_of("elsewhere/a.ts")).await.ok();
        sender.send(batch_of("companion/a.rs")).await.ok();
        until_runs(&runs, 1).await;
        for file in ["companion/b.rs", "companion/c.rs", "companion/d.rs"] {
            sender.send(batch_of(file)).await.ok();
        }
        drop(sender);
        finisher.send(()).ok();
        finisher.send(()).ok();
        serving.await.ok();
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn shutdown_stops_a_run_under_way() {
        let (sender, batches) = mpsc::channel(watcher::BATCH_CHANNEL_CAPACITY);
        // Held, never sent on: the run only ends when shutdown stops it
        let (_finisher, finish) = mpsc::unbounded_channel();
        let runs = Arc::new(AtomicUsize::new(0));
        let job = HeldJob {
            runs: Arc::clone(&runs),
            finish,
        };
        let shutdown = CancellationToken::new();
        let entries = vec!["companion".to_owned()];
        let stopping = shutdown.clone();
        let serving = tokio::spawn(async move { serve(batches, &entries, job, stopping).await });
        sender.send(batch_of("companion/a.rs")).await.ok();
        until_runs(&runs, 1).await;
        shutdown.cancel();
        serving.await.ok();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }
}
