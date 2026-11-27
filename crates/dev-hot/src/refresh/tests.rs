use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{json, Value};

use crate::refresh::*;

#[test]
fn only_pages_the_content_scripts_run_on_match() {
    let refresh = PageRefresh {
        matches: vec![
            "https://www.youtube.com/*".to_owned(),
            "https://www.youtube-nocookie.com/embed/*".to_owned(),
        ],
        ..PageRefresh::default()
    };
    assert!(refresh.is_matching("https://www.youtube.com/watch?v=1#t"));
    assert!(refresh.is_matching("https://www.youtube-nocookie.com/embed/a"));
    assert!(!refresh.is_matching("https://www.youtube-nocookie.com/watch"));
    assert!(!refresh.is_matching("http://www.youtube.com/"));
    assert!(!refresh.is_matching("https://example.com/https://www.youtube.com/"));
    assert!(!refresh.is_matching("about:blank"));
}

/// Tests run side by side, so each reading gets a folder of its own.
static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

fn read_fixture(manifest: &Value) -> Result<PageRefresh> {
    let fixture = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("dev-refresh-{}-{fixture}", std::process::id()));
    std::fs::create_dir_all(&root)?;
    std::fs::write(root.join(MANIFEST_FILE), manifest.to_string())?;
    for (file, text) in [
        ("a.css", "body {}"),
        ("isolated.js", "bridge()"),
        ("main.js", "run()"),
        ("worker.js", "serve()"),
    ] {
        std::fs::write(root.join(file), text)?;
    }
    let refresh = PageRefresh::read(&root);
    std::fs::remove_dir_all(&root)?;
    refresh
}

fn fixture_manifest(version: &str, permissions: &[&str]) -> Value {
    json!({
        "version": version,
        "permissions": permissions,
        "icons": {"16": "icons/16.png"},
        "action": {"default_icon": "icons/action.png"},
        "background": {"service_worker": "worker.js"},
        "content_scripts": [
            {"matches": ["https://a.b/*"], "css": ["a.css"], "js": ["isolated.js"]},
            {"matches": ["https://a.b/*"], "js": ["main.js"], "world": "MAIN"},
        ],
    })
}

#[test]
fn each_context_gets_its_own_scripts() -> Result<()> {
    let refresh = read_fixture(&fixture_manifest("1", &["storage"]))?;
    assert_eq!(refresh.matches, ["https://a.b/*"]);
    assert!(refresh
        .style_expression
        .contains(r#"[["a.css","body {}"]]"#));
    assert_eq!(
        refresh.script_source("main.js"),
        Some("run()\n//# sourceURL=main.js")
    );
    assert_eq!(
        refresh.script_source("isolated.js"),
        Some("bridge()\n//# sourceURL=isolated.js")
    );
    assert!(refresh.is_background("worker.js"));
    assert_eq!(
        refresh.icon_files,
        BTreeSet::from(["icons/16.png".to_owned(), "icons/action.png".to_owned()])
    );
    Ok(())
}

#[test]
fn only_files_in_reach_swap() -> Result<()> {
    let refresh = read_fixture(&fixture_manifest("1", &["storage"]))?;
    let loaded = refresh.manifest_stamp;
    assert!(refresh.is_swappable("a.css", false, loaded));
    for extension_file in ["isolated.js", "worker.js", "icons/16.png"] {
        assert!(refresh.is_swappable(extension_file, true, loaded));
        assert!(!refresh.is_swappable(extension_file, false, loaded));
    }
    assert!(refresh.is_swappable(MANIFEST_FILE, true, loaded));
    assert!(!refresh.is_swappable(MANIFEST_FILE, true, loaded + 1));
    assert!(!refresh.is_swappable("chunk.js", true, loaded));
    Ok(())
}

#[test]
fn only_a_manifest_key_the_extension_reads_changes_the_stamp() -> Result<()> {
    let first = read_fixture(&fixture_manifest("1", &["storage"]))?;
    let bumped = read_fixture(&fixture_manifest("2.0.0", &["storage"]))?;
    let widened = read_fixture(&fixture_manifest("1", &["storage", "tabs"]))?;
    assert_eq!(first.manifest_stamp, bumped.manifest_stamp);
    assert_ne!(first.manifest_stamp, widened.manifest_stamp);
    Ok(())
}

#[test]
fn the_mark_changes_with_the_scripts() {
    let script = |source: &str| Script {
        file: "main.js".to_owned(),
        source: source.to_owned(),
    };
    let first = PageRefresh {
        page_scripts: vec![script("one")],
        ..PageRefresh::default()
    };
    let second = PageRefresh {
        page_scripts: vec![script("two")],
        ..PageRefresh::default()
    };
    assert_ne!(first.mark_expression(), second.mark_expression());
    assert_eq!(first.mark_expression(), first.clone().mark_expression());
}
