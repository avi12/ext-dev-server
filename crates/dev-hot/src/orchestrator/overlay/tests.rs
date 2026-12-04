use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;

use crate::continuity::swap::{InPlace, SwapSettings};
use crate::extension::refresh::{PageRefresh, Script};
use crate::orchestrator::overlay::{forget_own_files, Messages, Overlay};
use crate::orchestrator::Build;

fn output_directory() -> PathBuf {
    std::env::temp_dir().join(format!("dev-overlay-{}", std::process::id()))
}

fn refresh_with(message: &str) -> PageRefresh {
    let swap = SwapSettings {
        in_place: InPlace {
            should_apply_locales: true,
            ..InPlace::default()
        },
        ..SwapSettings::default()
    };
    PageRefresh {
        swap: Arc::new(swap),
        messages: Arc::new(json!({ "en": { "hello": { "message": message } } })),
        manifest: json!({}),
        output_directory: output_directory(),
        isolated_scripts: vec![Script {
            file: "content.js".to_owned(),
            source: "run();".into(),
            copy: String::new(),
        }],
        ..PageRefresh::default()
    }
}

fn build_of(message: &str) -> Build {
    let mut build = Build {
        changed_files: vec!["devserver-i18n.js".to_owned()],
        removed_files: Vec::new(),
        refresh: refresh_with(message),
    };
    forget_own_files(&mut build);
    build
}

#[test]
fn the_messages_script_the_server_wrote_is_no_change_of_the_build() {
    let mut build = build_of("one");
    build.changed_files = vec!["devserver-i18n.js".to_owned(), "content.js".to_owned()];
    build.removed_files = vec!["devserver-i18n.js".to_owned()];
    forget_own_files(&mut build);
    assert_eq!(build.changed_files, ["content.js"]);
    assert_eq!(build.removed_files, Vec::<String>::new());
}

#[test]
fn rebuilt_messages_override_the_loaded_ones_from_the_first_change_on() -> std::io::Result<()> {
    std::fs::create_dir_all(output_directory())?;
    let mut overlay = Overlay::new(&refresh_with("one"));

    let mut same = build_of("one");
    assert_eq!(overlay.messages(&mut same, false), None);
    assert_eq!(same.changed_files, Vec::<String>::new());

    let mut changed = build_of("two");
    assert!(overlay.messages(&mut changed, false).is_some());
    assert_eq!(changed.changed_files, ["content.js"]);

    // Later builds keep the override, which counts as no further change
    let mut later = build_of("two");
    assert_eq!(overlay.messages(&mut later, false), None);
    let script = later.refresh.isolated_scripts.first();
    assert!(script.is_some_and(|script| script.source.contains("getMessage")));

    // Back to the loaded messages is a change too, since the contexts answer with the last ones
    let mut reverted = build_of("one");
    assert!(overlay.messages(&mut reverted, false).is_some());
    std::fs::remove_dir_all(output_directory())
}

#[test]
fn written_tables_take_changed_messages_without_a_stand_in() {
    let mut overlay = Overlay::new(&refresh_with("one"));

    let mut changed = build_of("two");
    let written = overlay.messages(&mut changed, true);
    assert_eq!(written, Some(Messages::Written));
    assert_eq!(changed.changed_files, ["content.js"]);
    assert!(changed.refresh.rerun_files.contains("content.js"));
    let script = changed.refresh.isolated_scripts.first();
    assert!(script.is_some_and(|script| !script.source.contains("getMessage")));

    let mut later = build_of("two");
    assert_eq!(overlay.messages(&mut later, true), None);
}
