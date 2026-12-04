use serde_json::Value;
use std::collections::VecDeque;
use std::future::{ready, Future};
use std::sync::{Arc, Mutex, PoisonError};

use crate::changes::watcher::{ChangeEvent, ChangeKind};
use crate::continuity::jobs::JobSettings;
use crate::continuity::swap::SwapSettings;
use crate::error::Error;
use crate::extension::pages::hot::ServedScripts;
use crate::extension::pages::{ExtensionPage, PagePlan};
use crate::extension::refresh::{Script, MANIFEST_FILE};
use crate::orchestrator::*;
use crate::types::RelPath;

mod jobs;
mod manifest;

const PAGE_SCRIPT: &str = "main.js";
const ISOLATED_SCRIPT: &str = "bridge.js";
const BACKGROUND_SCRIPT: &str = "background.js";
const EVENT_PAGE_SCRIPT: &str = "event-page.js";
const ICON: &str = "icons/16.png";
const POPUP_PAGE: &str = "popup.html";
const POPUP_CHUNK: &str = "chunks/popup-A.js";
const OLD_POPUP_CHUNK: &str = "chunks/popup-old.js";
const LOADED_MANIFEST: u64 = 1;
/// A rebuilt manifest the fake browser takes live.
const LIVE_MANIFEST: u64 = LOADED_MANIFEST + 2;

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
        source: format!("{file}()").into(),
        copy: file.to_owned(),
    }
}

fn refresh(manifest_stamp: u64) -> PageRefresh {
    PageRefresh {
        page_scripts: vec![script(PAGE_SCRIPT)],
        isolated_scripts: vec![script(ISOLATED_SCRIPT)],
        background: Some(script(BACKGROUND_SCRIPT)),
        background_files: [EVENT_PAGE_SCRIPT.to_owned()].into(),
        icon_files: [ICON.to_owned()].into(),
        loaded_files: [ICON.to_owned()].into(),
        manifest_stamp,
        pages: vec![ExtensionPage {
            file: POPUP_PAGE.to_owned(),
            files: [POPUP_PAGE.to_owned(), POPUP_CHUNK.to_owned()].into(),
            script_stamp: manifest_stamp,
            ..ExtensionPage::default()
        }],
        swap: Arc::new(SwapSettings {
            rerun_after_background_swap: vec![ISOLATED_SCRIPT.to_owned()],
            ..SwapSettings::default()
        }),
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
                removed_files: vec![OLD_POPUP_CHUNK.to_owned()],
                refresh: refresh(manifest_stamp),
            }),
            Outcome::Theme { files } => Ok(Build {
                changed_files: files.iter().map(|&file| file.to_owned()).collect(),
                removed_files: Vec::new(),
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
    is_reloadable: bool,
    /// What each busy probe answers in turn, none being a failed one; idle once they run out.
    busy_answers: Mutex<VecDeque<Option<bool>>>,
}

impl BrowserDriver for FakeDriver {
    fn is_extension_reachable(&self) -> bool {
        self.is_extension_reachable
    }

    fn is_reloadable_in_place(&self) -> bool {
        self.is_reloadable
    }

    fn is_load_intercepted(&self) -> bool {
        true
    }

    fn is_reload_restarting_scripts(&self) -> bool {
        false
    }

    fn intercept_loads(&self, swapped: Option<Arc<PageRefresh>>) {
        let state = if swapped.is_some() { "on" } else { "off" };
        self.log.push(format!("intercept {state}"));
    }

    fn swap_background(&self, _refresh: &PageRefresh) -> impl Future<Output = Result<bool>> + Send {
        self.log.push("swap background");
        ready(Ok(true))
    }

    fn is_busy(&self, _probe: &str) -> impl Future<Output = Result<bool>> + Send {
        let is_busy = self
            .busy_answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(Some(false));
        self.log.push(match is_busy {
            Some(true) => "busy",
            Some(false) => "idle",
            None => "probe failed",
        });
        ready(is_busy.ok_or(Error::Timeout("a busy probe's answer")))
    }

    fn apply_manifest(
        &self,
        _loaded: &Value,
        built: &PageRefresh,
    ) -> impl Future<Output = Result<bool>> + Send {
        let is_live = built.manifest_stamp == LIVE_MANIFEST;
        if is_live {
            self.log.push("apply manifest");
        }
        ready(Ok(is_live))
    }

    fn redraw_icon(&self) -> impl Future<Output = Result<bool>> + Send {
        self.log.push("redraw icon");
        ready(Ok(true))
    }

    fn reload_extension(
        &self,
        _loaded: &PageRefresh,
    ) -> impl Future<Output = Result<usize>> + Send {
        self.log.push("reload extension");
        ready(Ok(0))
    }

    fn repaint_theme(&self, _theme: &PageRefresh) -> impl Future<Output = Result<()>> + Send {
        self.log.push("repaint theme");
        ready(Ok(()))
    }

    fn refresh_pages(&self, refresh: &PageRefresh) -> impl Future<Output = Result<usize>> + Send {
        let isolated = refresh.isolated_scripts.len();
        let reruns: Vec<&str> = refresh.rerun_files.iter().map(String::as_str).collect();
        let rerun = if reruns.is_empty() {
            String::new()
        } else {
            format!(", rerun {}", reruns.join(" "))
        };
        self.log
            .push(format!("swap pages, {isolated} isolated{rerun}"));
        ready(Ok(1))
    }

    fn forget_cached_files(
        &self,
        _refresh: &PageRefresh,
    ) -> impl Future<Output = Result<()>> + Send {
        self.log.push("forget cached files");
        ready(Ok(()))
    }

    fn serve_hot_scripts(&self, _scripts: ServedScripts) -> bool {
        false
    }

    fn refresh_extension_pages(
        &self,
        plan: &PagePlan,
    ) -> impl Future<Output = Result<usize>> + Send {
        let files: Vec<&str> = plan
            .updates
            .iter()
            .map(|update| update.file.as_str())
            .collect();
        self.log
            .push(format!("update extension pages {}", files.join(" ")));
        ready(Ok(files.len()))
    }
}

/// One run of the loop.
struct Scenario {
    batch_count: usize,
    outcome: Outcome,
    is_extension_reachable: bool,
    /// What the busy probe answers in turn; none means the project has no jobs.
    busy_answers: &'static [Option<bool>],
    /// Whether the browser reads again whatever the extension was loaded with.
    is_reloadable: bool,
}

async fn run_batches(
    batch_count: usize,
    outcome: Outcome,
    is_extension_reachable: bool,
) -> Vec<String> {
    run_scenario(Scenario {
        batch_count,
        outcome,
        is_extension_reachable,
        busy_answers: &[],
        is_reloadable: false,
    })
    .await
}

async fn run_scenario(scenario: Scenario) -> Vec<String> {
    let Scenario {
        batch_count,
        outcome,
        is_extension_reachable,
        busy_answers,
        is_reloadable,
    } = scenario;
    let log = Log::default();
    let driver = FakeDriver {
        log: log.clone(),
        is_extension_reachable,
        is_reloadable,
        busy_answers: Mutex::new(busy_answers.iter().copied().collect()),
    };
    let jobs = if busy_answers.is_empty() {
        JobSettings::default()
    } else {
        JobSettings {
            busy_when: Some("isDownloading()".to_owned()),
            pages: [POPUP_PAGE.to_owned()].into(),
            ..JobSettings::default()
        }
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
    let loaded = Loaded {
        refresh: refresh(LOADED_MANIFEST),
        pages: PageSettings::default(),
        jobs,
    };
    run(receiver, builder, driver, loaded, shutdown).await;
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
        "intercept on",
        "swap pages, 1 isolated, rerun bridge.js",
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
    let extension_files: [&'static [&'static str]; 2] = [&[BACKGROUND_SCRIPT], &[ICON]];
    for files in extension_files {
        assert_eq!(run_one(changed(files), false).await, reloaded);
    }
    let page_only = ["build", "intercept on", "swap pages, 1 isolated"];
    assert_eq!(run_one(changed(&[PAGE_SCRIPT]), false).await, page_only);
}

#[tokio::test]
async fn a_browser_that_reads_anything_again_reloads_for_the_manifest_alone() {
    let run = |outcome| {
        run_scenario(Scenario {
            batch_count: 1,
            outcome,
            is_extension_reachable: false,
            busy_answers: &[],
            is_reloadable: true,
        })
    };
    let swapped = run(changed(&[ICON, "chunk.js"])).await;
    assert!(
        !swapped.iter().any(|line| line == "reload extension"),
        "{swapped:?}"
    );
    let manifest = Outcome::Changed {
        files: &[MANIFEST_FILE],
        manifest_stamp: LOADED_MANIFEST + 1,
    };
    let reloaded = run(manifest).await;
    assert!(
        reloaded.iter().any(|line| line == "reload extension"),
        "{reloaded:?}"
    );
}

#[tokio::test]
async fn a_background_document_out_of_reach_is_restarted_not_reloaded() {
    let restarted = [
        "build",
        "swap background",
        "intercept on",
        "swap pages, 1 isolated, rerun bridge.js",
    ];
    let outcome = changed(&[EVENT_PAGE_SCRIPT]);
    assert_eq!(run_one(outcome, false).await, restarted);
}

#[tokio::test]
async fn a_change_to_files_read_from_disk_neither_reloads_nor_reruns_anything() {
    for is_extension_reachable in [true, false] {
        let assets = changed(&["images/photo.png", "data.json"]);
        let forgotten = ["build", "forget cached files"];
        assert_eq!(run_one(assets, is_extension_reachable).await, forgotten);
    }
}

#[tokio::test]
async fn any_change_to_a_theme_repaints_it() {
    let theme = Outcome::Theme {
        files: &[MANIFEST_FILE],
    };
    assert_eq!(run_one(theme, true).await, ["build", "repaint theme"]);
}

#[tokio::test]
async fn an_extension_page_change_touches_that_page_alone() {
    let rebuilt_popup = Outcome::Changed {
        files: &[POPUP_PAGE, POPUP_CHUNK, OLD_POPUP_CHUNK],
        manifest_stamp: LOADED_MANIFEST + 1,
    };
    let expected = ["build", "update extension pages popup.html"];
    assert_eq!(run_one(rebuilt_popup, true).await, expected);
}
