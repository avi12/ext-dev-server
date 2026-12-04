use crate::extension::refresh::MANIFEST_FILE;
use crate::orchestrator::tests::{run_one, Outcome, ISOLATED_SCRIPT, LIVE_MANIFEST};

#[tokio::test]
async fn a_manifest_the_browser_takes_live_reloads_nothing() {
    let manifest = Outcome::Changed {
        files: &[MANIFEST_FILE],
        manifest_stamp: LIVE_MANIFEST,
    };
    let applied = run_one(manifest, true).await;
    assert!(applied.contains(&"apply manifest".to_owned()));
    assert!(!applied.contains(&"reload extension".to_owned()));
    // Another file that takes a reload leaves the manifest to it
    let with_background = Outcome::Changed {
        files: &[ISOLATED_SCRIPT, MANIFEST_FILE],
        manifest_stamp: LIVE_MANIFEST,
    };
    let reloaded = run_one(with_background, false).await;
    assert!(!reloaded.contains(&"apply manifest".to_owned()));
    assert!(reloaded.contains(&"reload extension".to_owned()));
}
