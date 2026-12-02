use std::sync::atomic::{AtomicU32, Ordering};

use crate::extension::pages::*;
use crate::extension::refresh::PageRefresh;
use crate::types::RelPath;

const POPUP_HTML: &str = r#"<html><head>
<script type="module" src="/chunks/popup-A.js"></script>
<link rel="stylesheet" href="/assets/popup-A.css">
</head><body></body></html>"#;

/// Tests run side by side, so each build gets a folder of its own.
static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// Writes `files` as a build output and reads its pages.
fn read_fixture(files: &[(&str, &str)]) -> Result<Vec<ExtensionPage>> {
    let fixture = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("dev-pages-{}-{fixture}", std::process::id()));
    for (file, text) in files {
        let path = root.join(file);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, text)?;
    }
    let pages = read_pages(&root);
    std::fs::remove_dir_all(&root)?;
    pages
}

fn popup_build(chunk: &str, css: &str) -> Result<Vec<ExtensionPage>> {
    read_fixture(&[
        ("popup.html", POPUP_HTML),
        ("chunks/popup-A.js", chunk),
        ("chunks/shared-B.js", "export const shared = 1;"),
        ("assets/popup-A.css", css),
        ("content-scripts/content.js", "run()"),
    ])
}

const CHUNK: &str = r#"import{shared}from"./shared-B.js";mount(shared);"#;

#[test]
fn a_page_owns_its_scripts_their_imports_and_its_stylesheets() -> Result<()> {
    let pages = popup_build(CHUNK, "body {}")?;
    let [popup] = pages.as_slice() else {
        panic!("one page expected, read {pages:?}");
    };
    let files: Vec<&str> = popup.files.iter().map(String::as_str).collect();
    assert_eq!(
        files,
        [
            "assets/popup-A.css",
            "chunks/popup-A.js",
            "chunks/shared-B.js",
            "popup.html"
        ]
    );
    assert_eq!(popup.entry_scripts, ["chunks/popup-A.js"]);
    Ok(())
}

#[test]
fn a_stylesheet_change_alone_keeps_the_script_stamp() -> Result<()> {
    let before = popup_build(CHUNK, "body {}")?;
    let restyled = popup_build(CHUNK, "body { color: red }")?;
    let rescripted = popup_build("mount(2)", "body {}")?;
    let stamps = |pages: &[ExtensionPage]| {
        pages
            .first()
            .map(|page| (page.script_stamp, page.style_stamp))
    };
    let (Some(old), Some(styled), Some(scripted)) =
        (stamps(&before), stamps(&restyled), stamps(&rescripted))
    else {
        panic!("a popup expected");
    };
    assert_eq!(old.0, styled.0);
    assert_ne!(old.1, styled.1);
    assert_ne!(old.0, scripted.0);
    Ok(())
}

fn page(file: &str, script_stamp: u64) -> ExtensionPage {
    ExtensionPage {
        file: file.to_owned(),
        files: [file.to_owned(), format!("{file}.js")].into(),
        script_stamp,
        ..ExtensionPage::default()
    }
}

#[test]
fn only_pages_holding_a_changed_file_are_touched() {
    let pages = [page("popup.html", 2), page("options.html", 1)];
    let previous = [("popup.html".to_owned(), 1), ("options.html".to_owned(), 1)].into();
    let changed = ["popup.html.js", "options.html.js"].into();
    let touched: Vec<(&str, Touched)> = touched_pages(&pages, &previous, &changed)
        .into_iter()
        .map(|(page, part)| (page.file.as_str(), part))
        .collect();
    assert_eq!(
        touched,
        [
            ("popup.html", Touched::Scripts),
            ("options.html", Touched::Styles)
        ]
    );
    let untouched = ["content.js"].into();
    assert_eq!(touched_pages(&pages, &previous, &untouched), Vec::new());
}

#[test]
fn an_update_is_found_by_the_open_page_path() {
    let plan = PagePlan {
        updates: vec![PageUpdate {
            file: "popup.html".to_owned(),
            action: PageAction::Reload,
            style_expression: String::new(),
        }],
    };
    assert!(plan.update_for("popup.html?tab=1#top").is_some());
    assert!(plan.update_for("options.html").is_none());
}

fn refresh_of(pages: Vec<ExtensionPage>) -> PageRefresh {
    PageRefresh {
        pages,
        ..PageRefresh::default()
    }
}

#[tokio::test]
async fn each_page_takes_a_change_the_way_the_project_asks() {
    let settings = PageSettings {
        policies: [("hot.html".to_owned(), PagePolicy::Hot)].into(),
        keep_alive: ["offscreen.html".to_owned()].into(),
        ..PageSettings::default()
    };
    let loaded = refresh_of(vec![
        page("popup.html", 1),
        page("options.html", 1),
        page("hot.html", 1),
        page("offscreen.html", 1),
    ]);
    let mut swapper = PageSwapper::new(settings, &loaded);
    let rebuilt = refresh_of(vec![
        page("popup.html", 2),
        page("options.html", 1),
        page("hot.html", 2),
        page("offscreen.html", 2),
    ]);
    let changed = [
        "popup.html.js",
        "options.html.js",
        "hot.html.js",
        "offscreen.html.js",
    ]
    .into();
    let sources = [RelPath::new("src/entrypoints/hot/App.svelte")];
    let plan = swapper.plan(&rebuilt, &changed, &sources).await;
    let actions: Vec<(&str, &PageAction)> = plan
        .updates
        .iter()
        .map(|update| (update.file.as_str(), &update.action))
        .collect();
    // No hot compiler runs here, so the hot page has no boundary and reloads
    assert_eq!(
        actions,
        [
            ("popup.html", &PageAction::Reload),
            ("options.html", &PageAction::Styles),
            ("hot.html", &PageAction::Reload),
            ("offscreen.html", &PageAction::Close),
        ]
    );
    let again = swapper.plan(&rebuilt, &changed, &sources).await;
    assert!(again
        .updates
        .iter()
        .all(|update| update.action == PageAction::Styles || update.action == PageAction::Close));
}

#[test]
fn a_page_without_a_policy_reloads() {
    let settings = PageSettings {
        policies: [("popup.html".to_owned(), PagePolicy::Hot)].into(),
        ..PageSettings::default()
    };
    assert_eq!(settings.policy("popup.html"), PagePolicy::Hot);
    assert_eq!(settings.policy("options.html"), PagePolicy::Reload);
}
