use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::extension::refresh::*;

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
    read_fixture_with(manifest, "run()", SwapSettings::default())
}

fn read_fixture_with(manifest: &Value, main: &str, swap: SwapSettings) -> Result<PageRefresh> {
    let fixture = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("dev-refresh-{}-{fixture}", std::process::id()));
    std::fs::create_dir_all(&root)?;
    std::fs::write(root.join(MANIFEST_FILE), manifest.to_string())?;
    for (file, text) in [
        ("a.css", "body {}"),
        ("isolated.js", "bridge()"),
        ("main.js", main),
        ("worker.js", "serve()"),
        ("page.js", "inject()"),
    ] {
        std::fs::write(root.join(file), text)?;
    }
    let refresh = PageRefresh::read(&root, Arc::new(swap));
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
fn a_manifest_v2_background_page_and_what_it_runs_restart_the_background() -> Result<()> {
    let fixture = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("dev-refresh-{}-{fixture}", std::process::id()));
    std::fs::create_dir_all(&root)?;
    let manifest = json!({
        "manifest_version": 2,
        "browser_action": {"default_icon": "action.png", "default_popup": "popup.html"},
        "background": {"page": "/background.html", "persistent": false},
    });
    for (file, text) in [
        (MANIFEST_FILE, manifest.to_string().as_str()),
        (
            "background.html",
            r#"<script src="background.js"></script>"#,
        ),
        ("background.js", r#"import "./shared.js""#),
        ("shared.js", "share()"),
        ("popup.html", r#"<script src="popup.js"></script>"#),
        ("popup.js", r#"import "./shared.js""#),
    ] {
        std::fs::write(root.join(file), text)?;
    }
    let refresh = PageRefresh::read(&root, Arc::default());
    std::fs::remove_dir_all(&root)?;
    let refresh = refresh?;
    let loaded = refresh.manifest_stamp;
    for file in ["background.html", "background.js", "shared.js"] {
        assert!(refresh.is_swappable(file, false, loaded), "{file}");
        assert!(refresh.is_run_by_background(file, false), "{file}");
    }
    assert!(!refresh.is_run_by_background("popup.js", false));
    assert!(refresh.is_swappable("popup.js", false, loaded));
    let pages: Vec<&str> = refresh
        .pages
        .iter()
        .map(|page| page.file.as_str())
        .collect();
    assert_eq!(pages, ["popup.html"]);
    assert!(refresh.icon_files.contains("action.png"));
    Ok(())
}

#[test]
fn a_background_scripts_list_restarts_the_background_in_either_version() -> Result<()> {
    let refresh = read_fixture(&json!({
        "background": {"scripts": ["worker.js"], "persistent": true},
    }))?;
    assert!(refresh.background.is_none());
    assert!(refresh.is_swappable("worker.js", false, refresh.manifest_stamp));
    assert!(refresh.is_run_by_background("worker.js", false));
    Ok(())
}

#[test]
fn a_service_worker_also_listed_for_firefox_still_swaps_in_chromium() -> Result<()> {
    let refresh = read_fixture(&json!({
        "background": {"service_worker": "worker.js", "scripts": ["worker.js"]},
    }))?;
    for is_extension_reachable in [true, false] {
        assert!(refresh.is_swappable("worker.js", is_extension_reachable, refresh.manifest_stamp));
        assert!(refresh.is_run_by_background("worker.js", is_extension_reachable));
    }
    Ok(())
}

#[test]
fn a_build_is_source_mapped_only_when_every_script_is() -> Result<()> {
    let refresh = read_fixture(&fixture_manifest("1", &["storage"]))?;
    assert!(!refresh.is_source_mapped());
    assert!(PageRefresh::default().is_source_mapped());
    Ok(())
}

#[test]
fn each_context_gets_its_own_scripts() -> Result<()> {
    let refresh = read_fixture(&fixture_manifest("1", &["storage"]))?;
    assert_eq!(refresh.matches, ["https://a.b/*"]);
    assert!(refresh
        .style_expression
        .contains(r#"[["a.css","body {}"]]"#));
    let main = refresh.script_source("main.js").unwrap_or_default();
    assert!(main.starts_with("run()\n//# sourceURL=main.js?ext-dev-build="));
    let isolated = refresh.script_source("isolated.js").unwrap_or_default();
    assert!(isolated.starts_with("bridge()\n//# sourceURL=isolated.js?ext-dev-build="));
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
    // Every driver reaches the content scripts' own worlds
    assert!(refresh.is_swappable("isolated.js", false, loaded));
    for extension_file in ["worker.js", "icons/16.png"] {
        assert!(refresh.is_swappable(extension_file, true, loaded));
        assert!(!refresh.is_swappable(extension_file, false, loaded));
    }
    assert!(refresh.is_swappable(MANIFEST_FILE, true, loaded));
    assert!(!refresh.is_swappable(MANIFEST_FILE, true, loaded + 1));
    // A script nothing holds is read off disk by whatever next asks for it
    assert!(refresh.is_swappable("chunk.js", true, loaded));
    assert!(refresh.is_run_on_request("chunk.js"));
    assert!(!refresh.is_run_on_request("isolated.js"));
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
        source: source.into(),
        copy: "main.js".to_owned(),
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

#[test]
fn every_copy_is_named_after_its_build() -> Result<()> {
    let manifest = fixture_manifest("1", &["storage"]);
    let first = read_fixture(&manifest)?;
    let again = read_fixture(&manifest)?;
    let changed = read_fixture_with(&manifest, "run(2)", SwapSettings::default())?;
    let copy_of = |refresh: &PageRefresh, file: &str| {
        refresh
            .content_scripts()
            .find(|script| script.file == file)
            .map(|script| script.copy.clone())
    };
    assert_eq!(copy_of(&first, "main.js"), copy_of(&again, "main.js"));
    // An unchanged file is a new copy in a new build, so the old copy is told apart from it
    assert_ne!(
        copy_of(&first, "isolated.js"),
        copy_of(&changed, "isolated.js")
    );
    assert_eq!(first.mark_expression(), again.mark_expression());
    Ok(())
}

#[test]
fn injected_scripts_are_read_and_swap_like_page_scripts() -> Result<()> {
    let swap = SwapSettings {
        injected_scripts: vec!["page.js".to_owned()],
        ..SwapSettings::default()
    };
    let refresh = read_fixture_with(&fixture_manifest("1", &["storage"]), "run()", swap)?;
    assert!(refresh
        .script_source("page.js")
        .is_some_and(|source| source.starts_with("inject()")));
    assert!(refresh.is_swappable("page.js", false, refresh.manifest_stamp));
    Ok(())
}

#[test]
fn only_files_the_browser_reads_on_request_are_assets() -> Result<()> {
    let mut manifest = fixture_manifest("1", &["storage"]);
    if let Value::Object(keys) = &mut manifest {
        keys.insert(
            "declarative_net_request".to_owned(),
            json!({"rule_resources": [{"id": "a", "enabled": true, "path": "/rules.json"}]}),
        );
        keys.insert(
            "web_accessible_resources".to_owned(),
            json!([{"resources": ["photo.png"], "matches": ["<all_urls>"]}]),
        );
    }
    let refresh = read_fixture_with(&manifest, "run()", SwapSettings::default())?;
    let loaded = refresh.manifest_stamp;
    for asset in ["photo.png", "data.json", "font.woff2", "add.wasm"] {
        assert!(refresh.is_swappable(asset, false, loaded), "{asset}");
    }
    let taken_at_load = ["rules.json", "icons/16.png", "_locales/en/messages.json"];
    for file in taken_at_load {
        assert!(!refresh.is_swappable(file, false, loaded), "{file}");
    }
    // A content script's stylesheet is handed to the open pages
    assert!(!refresh.is_asset("a.css"));
    Ok(())
}

#[test]
fn a_tab_is_reloaded_only_for_a_rebuilt_script_that_runs_in_it() -> Result<()> {
    let swap = SwapSettings {
        reload_tabs_for: vec!["main.js".to_owned()],
        ..SwapSettings::default()
    };
    let mut refresh = read_fixture_with(&fixture_manifest("1", &["storage"]), "run()", swap)?;
    assert!(!refresh.is_swappable("main.js", true, refresh.manifest_stamp));
    assert!(!refresh.is_reloaded_on("https://a.b/watch"));
    refresh.reload_files.insert("main.js".to_owned());
    assert!(refresh.is_reloaded_on("https://a.b/watch"));
    assert!(!refresh.is_reloaded_on("https://c.d/"));
    let plain = read_fixture(&fixture_manifest("1", &["storage"]))?;
    assert!(!plain.is_reloaded_on("https://a.b/watch"));
    Ok(())
}

#[test]
fn a_reload_that_restarts_scripts_reloads_the_tabs_of_unchanged_never_swapped_ones() -> Result<()> {
    let swap = SwapSettings {
        reload_tabs_for: vec!["main.js".to_owned()],
        ..SwapSettings::default()
    };
    let refresh = read_fixture_with(&fixture_manifest("1", &["storage"]), "run()", swap)?;
    let other_files = ["bridge.js".to_owned()];
    let url = "https://a.b/watch";
    assert!(!refresh.for_reload(&other_files, false).is_reloaded_on(url));
    assert!(refresh.for_reload(&other_files, true).is_reloaded_on(url));
    let changed = ["main.js".to_owned()];
    assert!(refresh.for_reload(&changed, false).is_reloaded_on(url));
    Ok(())
}

#[test]
fn registered_scripts_join_the_manifest_ones_and_replace_the_earlier_merge() -> Result<()> {
    let fixture = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
    let root =
        std::env::temp_dir().join(format!("dev-registered-{}-{fixture}", std::process::id()));
    std::fs::create_dir_all(root.join("content-scripts"))?;
    std::fs::write(
        root.join(MANIFEST_FILE),
        fixture_manifest("1", &[]).to_string(),
    )?;
    for (file, text) in [
        ("a.css", "body {}"),
        ("isolated.js", "bridge()"),
        ("main.js", "run()"),
        ("worker.js", "serve()"),
        ("content-scripts/twitch.js", "twitch()"),
        ("content-scripts/twitch.css", "nav {}"),
    ] {
        std::fs::write(root.join(file), text)?;
    }
    let loaded = PageRefresh::read(&root, Arc::new(SwapSettings::default()))?;
    let registered: Vec<ContentScriptEntry> = serde_json::from_value(json!([
        {"id": "twitch", "matches": ["https://www.twitch.tv/*"], "js": ["content-scripts/twitch.js"], "css": ["content-scripts/twitch.css"], "runAt": "document_idle"},
        {"id": "gone", "matches": ["https://gone.test/*"], "js": ["content-scripts/gone.js"]},
    ]))?;
    let merged = loaded.with_registered(registered.clone())?;

    assert_eq!(merged.registered().len(), 1);
    assert!(merged.is_matching("https://www.twitch.tv/somebody"));
    assert!(merged.is_swappable("content-scripts/twitch.js", true, merged.manifest_stamp));
    let twitch = merged
        .script_source("content-scripts/twitch.js")
        .unwrap_or_default();
    let tag = format!("twitch.js?{BUILD_QUERY}={:x}", loaded.build_tag);
    assert!(twitch.starts_with("twitch()") && twitch.contains(&tag));
    assert_eq!(
        merged.script_source("main.js"),
        loaded.script_source("main.js")
    );

    let twitch_frame = FrameUrl {
        url: "https://www.twitch.tv/somebody",
        parent_url: None,
        is_top: true,
    };
    let frame = merged.frame_scripts(twitch_frame, None);
    assert_eq!(frame.isolated, ["content-scripts/twitch.js"]);
    assert_eq!(frame.style_sheets, ["content-scripts/twitch.css"]);
    let denied = HostAccess {
        origins: vec!["https://a.b/*".to_owned()],
    };
    assert_eq!(
        merged.frame_scripts(twitch_frame, Some(&denied)),
        FrameScripts::default()
    );

    // Merging again replaces the earlier merge, and an unregistered script is gone
    let again = merged.with_registered(registered)?;
    assert_eq!(again, merged);
    let unregistered = merged.with_registered(Vec::new())?;
    assert_eq!(unregistered.registered(), []);
    assert!(!unregistered.is_matching("https://www.twitch.tv/somebody"));
    assert_eq!(unregistered.isolated_scripts, loaded.isolated_scripts);
    std::fs::remove_dir_all(&root)?;
    Ok(())
}
