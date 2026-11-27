use std::future::{ready, Future};
use std::sync::{Arc, Mutex, PoisonError};

use crate::changes::watcher::{ChangeEvent, ChangeKind};
use crate::error::Error;
use crate::orchestrator::*;
use crate::refresh::{Script, MANIFEST_FILE};
use crate::types::RelPath;

const PAGE_SCRIPT: &str = "main.js";
const ISOLATED_SCRIPT: &str = "bridge.js";
const BACKGROUND_SCRIPT: &str = "background.js";
const ICON: &str = "icons/16.png";
const LOADED_MANIFEST: u64 = 1;

#[derive(Debug, Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn push(&self, line: impl Into<String>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line.into());
    }

    fn lines(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Changed {
        files: &'static [&'static str],
        manifest_stamp: u64,
    },
    Theme {
        files: &'static [&'static str],
    },
    Broken,
}

const fn changed(files: &'static [&'static str]) -> Outcome {
    Outcome::Changed {
        files,
        manifest_stamp: LOADED_MANIFEST,
    }
}

fn script(file: &str) -> Script {
    Script {
        file: file.to_owned(),
        source: format!("{file}()"),
    }
}

fn refresh(manifest_stamp: u64) -> PageRefresh {
    PageRefresh {
        page_scripts: vec![script(PAGE_SCRIPT)],
        isolated_scripts: vec![script(ISOLATED_SCRIPT)],
        background: Some(script(BACKGROUND_SCRIPT)),
        icon_files: [ICON.to_owned()].into(),
        manifest_stamp,
        ..PageRefresh::default()
    }
}

struct FakeBuilder {
    log: Log,
    outcome: Outcome,
}

impl Builder for FakeBuilder {
    fn build(&mut self) -> impl Future<Output = Result<Build>> + Send {
        self.log.push("build");
        let outcome = match self.outcome {
            Outcome::Changed {
                files,
                manifest_stamp,
            } => Ok(Build {
                changed_files: files.iter().map(|&file| file.to_owned()).collect(),
                refresh: refresh(manifest_stamp),
            }),
            Outcome::Theme { files } => Ok(Build {
                changed_files: files.iter().map(|&file| file.to_owned()).collect(),
                refresh: PageRefresh {
                    is_theme: true,
                    ..PageRefresh::default()
                },
            }),
            Outcome::Broken => Err(Error::Host {
                message: "broken".to_owned(),
            }),
        };
        ready(outcome)
    }
}

struct FakeDriver {
    log: Log,
    is_extension_reachable: bool,
}

impl BrowserDriver for FakeDriver {
    fn is_extension_reachable(&self) -> bool {
        self.is_extension_reachable
    }

    fn is_load_intercepted(&self) -> bool {
        true
    }

    fn intercept_loads(&self, swapped: Option<Arc<PageRefresh>>) {
        let state = if swapped.is_some() { "on" } else { "off" };
        self.log.push(format!("intercept {state}"));
    }

    fn swap_background(&self, _background: &Script) -> impl Future<Output = Result<bool>> + Send {
        self.log.push("swap background");
        ready(Ok(true))
    }

    fn redraw_icon(&self) -> impl Future<Output = Result<bool>> + Send {
        self.log.push("redraw icon");
        ready(Ok(true))
    }

    fn reload_extension(&self, _loaded: &PageRefresh) -> impl Future<Output = Result<()>> + Send {
        self.log.push("reload extension");
        ready(Ok(()))
    }

    fn repaint_theme(&self, _theme: &PageRefresh) -> impl Future<Output = Result<()>> + Send {
        self.log.push("repaint theme");
        ready(Ok(()))
    }

    fn refresh_pages(&self, refresh: &PageRefresh) -> impl Future<Output = Result<usize>> + Send {
        let isolated = refresh.isolated_scripts.len();
        self.log.push(format!("swap pages, {isolated} isolated"));
        ready(Ok(1))
    }
}

async fn run_batches(
    batch_count: usize,
    outcome: Outcome,
    is_extension_reachable: bool,
) -> Vec<String> {
    let log = Log::default();
    let driver = FakeDriver {
        log: log.clone(),
        is_extension_reachable,
    };
    let (sender, receiver) = mpsc::channel(batch_count);
    for _ in 0..batch_count {
        let events = vec![ChangeEvent {
            path: RelPath::new("src/a.ts"),
            kind: ChangeKind::Modified,
        }];
        sender.send(ChangeBatch { events }).await.ok();
    }
    drop(sender);
    let builder = FakeBuilder {
        log: log.clone(),
        outcome,
    };
    let shutdown = CancellationToken::new();
    run(receiver, builder, driver, LOADED_MANIFEST, shutdown).await;
    log.lines()
}

async fn run_one(outcome: Outcome, is_extension_reachable: bool) -> Vec<String> {
    run_batches(1, outcome, is_extension_reachable).await
}

#[tokio::test]
async fn queued_batches_merge_into_one_build() {
    assert_eq!(run_batches(2, changed(&[]), true).await, ["build"]);
}

#[tokio::test]
async fn an_unchanged_or_failed_build_touches_nothing() {
    for outcome in [changed(&[]), Outcome::Broken] {
        assert_eq!(run_one(outcome, true).await, ["build"]);
    }
}

#[tokio::test]
async fn every_script_and_icon_swaps_without_a_reload() {
    let outcome = changed(&[
        PAGE_SCRIPT,
        ISOLATED_SCRIPT,
        BACKGROUND_SCRIPT,
        ICON,
        MANIFEST_FILE,
    ]);
    let swapped = [
        "build",
        "swap background",
        "redraw icon",
        "swap pages, 1 isolated",
        "intercept on",
    ];
    assert_eq!(run_one(outcome, true).await, swapped);
}

#[tokio::test]
async fn only_what_is_out_of_reach_reloads_the_extension() {
    let reloaded = [
        "build",
        "intercept off",
        "reload extension",
        "swap pages, 0 isolated",
    ];
    let manifest = Outcome::Changed {
        files: &[PAGE_SCRIPT, MANIFEST_FILE],
        manifest_stamp: LOADED_MANIFEST + 1,
    };
    assert_eq!(run_one(manifest, true).await, reloaded);
    let extension_files: [&'static [&'static str]; 3] =
        [&[BACKGROUND_SCRIPT], &[ISOLATED_SCRIPT], &[ICON]];
    for files in extension_files {
        assert_eq!(run_one(changed(files), false).await, reloaded);
    }
    let page_only = ["build", "swap pages, 1 isolated", "intercept on"];
    assert_eq!(run_one(changed(&[PAGE_SCRIPT]), false).await, page_only);
}

#[tokio::test]
async fn any_change_to_a_theme_repaints_it() {
    let theme = Outcome::Theme {
        files: &[MANIFEST_FILE],
    };
    assert_eq!(run_one(theme, true).await, ["build", "repaint theme"]);
}
