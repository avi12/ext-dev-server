//! A running job holds what would interrupt it.

use crate::extension::refresh::MANIFEST_FILE;
use crate::orchestrator::tests::{
    changed, run_scenario, Outcome, Scenario, BACKGROUND_SCRIPT, EVENT_PAGE_SCRIPT,
    LOADED_MANIFEST, OLD_POPUP_CHUNK, PAGE_SCRIPT, POPUP_CHUNK, POPUP_PAGE,
};

async fn run_busy(outcome: Outcome, busy_answers: &'static [Option<bool>]) -> Vec<String> {
    run_scenario(Scenario {
        batch_count: 1,
        outcome,
        is_extension_reachable: true,
        busy_answers,
        is_reloadable: false,
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn a_running_job_holds_the_background_swap_until_it_ends() {
    let outcome = changed(&[PAGE_SCRIPT, BACKGROUND_SCRIPT]);
    let expected = [
        "build",
        "busy",
        "intercept on",
        "swap pages, 1 isolated",
        "busy",
        "idle",
        "swap background",
        "intercept on",
        "swap pages, 1 isolated, rerun bridge.js",
    ];
    assert_eq!(
        run_busy(outcome, &[Some(true), Some(true), Some(false)]).await,
        expected
    );
}

#[tokio::test(start_paused = true)]
async fn a_running_job_holds_a_background_document_restart_until_it_ends() {
    let lines = run_scenario(Scenario {
        batch_count: 1,
        outcome: changed(&[EVENT_PAGE_SCRIPT]),
        is_extension_reachable: false,
        busy_answers: &[Some(true), Some(false)],
        is_reloadable: false,
    })
    .await;
    let restarts = lines.iter().position(|line| line == "swap background");
    let idle = lines.iter().position(|line| line == "idle");
    assert!(idle.is_some() && restarts > idle, "{lines:?}");
}

#[tokio::test(start_paused = true)]
async fn a_running_job_holds_the_extension_reload_until_it_ends() {
    let manifest = Outcome::Changed {
        files: &[PAGE_SCRIPT, MANIFEST_FILE],
        manifest_stamp: LOADED_MANIFEST + 1,
    };
    let expected = [
        "build",
        "busy",
        "idle",
        "intercept off",
        "reload extension",
        "swap pages, 0 isolated",
    ];
    assert_eq!(
        run_busy(manifest, &[Some(true), Some(false)]).await,
        expected
    );
}

#[tokio::test(start_paused = true)]
async fn a_running_job_holds_the_pages_it_runs_in() {
    let rebuilt_popup = Outcome::Changed {
        files: &[POPUP_PAGE, POPUP_CHUNK, OLD_POPUP_CHUNK],
        manifest_stamp: LOADED_MANIFEST + 1,
    };
    let expected = ["build", "busy", "idle", "update extension pages popup.html"];
    assert_eq!(
        run_busy(rebuilt_popup, &[Some(true), Some(false)]).await,
        expected
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_busy_check_keeps_the_hold() {
    let manifest = Outcome::Changed {
        files: &[MANIFEST_FILE],
        manifest_stamp: LOADED_MANIFEST + 1,
    };
    let expected = [
        "build",
        "probe failed",
        "probe failed",
        "idle",
        "intercept off",
        "reload extension",
        "swap pages, 0 isolated",
    ];
    assert_eq!(
        run_busy(manifest, &[None, None, Some(false)]).await,
        expected
    );
}
