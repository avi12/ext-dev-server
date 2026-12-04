//! What swaps in place and what takes a reload.

use crate::extension::refresh::MANIFEST_FILE;
use crate::orchestrator::tests::{
    changed, run_one, run_scenario, Outcome, Scenario, BACKGROUND_SCRIPT, EVENT_PAGE_SCRIPT, ICON,
    ISOLATED_SCRIPT, LOADED_MANIFEST, PAGE_SCRIPT,
};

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
