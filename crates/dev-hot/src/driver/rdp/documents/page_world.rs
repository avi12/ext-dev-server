//! The page's own world of each tab, the one world the web console reaches. Its ledger has to be
//! there before the extension's first copy runs, or that copy is never known and so never
//! released: a hook in every content process installs it in each matching document as the document
//! is created, before any script runs, and the tabs open when the hook arrives get it through their
//! web console. Before a reinstall, which makes the extension start new copies in every open tab,
//! the copies already there are released.

use std::collections::BTreeSet;

use serde_json::{json, Value};
use tokio::time::timeout;

use crate::continuity::swap::SwapOrder;
use crate::driver::ledger::{self, LEDGER_URL};
use crate::driver::rdp::browser::process_script::{self, Hook, Moment};
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::DROP_STYLE_COPIES;
use crate::driver::rdp::{evaluate, field, text_at, ROOT_ACTOR};
use crate::driver::PAGE_REFRESH_TIMEOUT;
use crate::error::Result;
use crate::extension::content_scripts::FrameUrl;
use crate::extension::refresh::{PageRefresh, Script};

const HOOK_NAME: &str = "ledger-hook";

/// A tab's top frame at `url`, the one frame the web console reaches.
pub(in crate::driver::rdp) const fn top_frame(url: &str) -> FrameUrl<'_> {
    FrameUrl {
        url,
        parent_url: None,
        is_top: true,
    }
}

/// The files of the extension's scripts that run in the page's own world.
fn page_world_files(refresh: &PageRefresh) -> BTreeSet<&str> {
    refresh
        .page_scripts
        .iter()
        .chain(&refresh.injected_scripts)
        .map(|script| script.file.as_str())
        .collect()
}

/// The ledger the page's own world keeps. Firefox names no script URL for the add-on's own copies
/// there, so they count for its one page-world file, or for all of them when it has several; any
/// add-on's copies are recorded alike.
fn page_ledger(refresh: &PageRefresh) -> Result<String> {
    let files = page_world_files(refresh);
    let only_file = files.first().filter(|_file| files.len() == 1).copied();
    ledger::install_unnamed(&refresh.swap.restored_globals, only_file)
}

/// Has every content process install the page's ledger in each new document `refresh` matches.
async fn hook_new_documents(connection: &mut Connection, refresh: &PageRefresh) -> Result<()> {
    let ledger = page_ledger(refresh)?;
    let hook = Hook {
        name: HOOK_NAME,
        code: &ledger,
        moment: Moment::GlobalCreated,
        matches: Some(&refresh.matches),
        url: LEDGER_URL,
    };
    process_script::load(connection, hook).await
}

/// The actor and url of each open tab `refresh` matches.
pub(in crate::driver::rdp) async fn matching_tabs(
    connection: &mut Connection,
    refresh: &PageRefresh,
) -> Result<Vec<(String, String)>> {
    let reply = connection
        .request(json!({ "to": ROOT_ACTOR, "type": "listTabs" }))
        .await?;
    let tabs = reply.get("tabs").and_then(Value::as_array);
    Ok(tabs
        .into_iter()
        .flatten()
        .filter_map(|tab| {
            let url = field(tab, "url").unwrap_or_default();
            let actor = field(tab, "actor")?;
            refresh
                .is_matching(url)
                .then(|| (actor.to_owned(), url.to_owned()))
        })
        .collect())
}

/// The console of a tab's top frame.
pub(in crate::driver::rdp) async fn tab_console(
    connection: &mut Connection,
    tab: &str,
) -> Result<String> {
    let target = connection
        .request(json!({ "to": tab, "type": "getTarget" }))
        .await?;
    text_at(&target, "/frame/consoleActor")
}

/// Installs the ledger in one open tab and releases the copies it knows of the extension's
/// page-world files.
async fn release_tab(
    connection: &mut Connection,
    tab: &str,
    refresh: &PageRefresh,
    files: &BTreeSet<&str>,
) -> Result<()> {
    let console = tab_console(connection, tab).await?;
    evaluate(connection, &console, &page_ledger(refresh)?).await?;
    for file in files {
        evaluate(connection, &console, &ledger::release(Some(file), None)?).await?;
    }
    Ok(())
}

/// Readies the open tabs' own worlds for an install of `loaded`, when they keep a ledger: new
/// documents get one from the hook, open ones from their console, and the copies the extension
/// started before are released, since the install starts new ones.
pub(in crate::driver::rdp) async fn prepare_install(
    connection: &mut Connection,
    loaded: &PageRefresh,
) -> Result<()> {
    if !loaded.swap.is_ledger_kept() {
        return Ok(());
    }
    if let Err(error) = hook_new_documents(connection, loaded).await {
        tracing::warn!("new pages get no ledger before the extension's scripts: {error}");
    }
    let files = page_world_files(loaded);
    for (tab, _url) in matching_tabs(connection, loaded).await? {
        let releasing = release_tab(connection, &tab, loaded, &files);
        match timeout(PAGE_REFRESH_TIMEOUT, releasing).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!("RDP release in a tab skipped: {error}"),
            Err(_elapsed) => tracing::warn!("a tab stopped answering"),
        }
    }
    Ok(())
}

/// Marks the open tabs as handed what the install of `loaded` just started in them, so the
/// refresh that follows a reload adds no second copy of a script.
pub(in crate::driver::rdp) async fn mark_installed(
    connection: &mut Connection,
    loaded: &PageRefresh,
) -> Result<usize> {
    if loaded.matches.is_empty() {
        return Ok(0);
    }
    // The install brought the extension's own sheets up to date, so the older copies go
    let mark = format!(
        "{}; {DROP_STYLE_COPIES}",
        loaded.installed_mark_expression()
    );
    let mut marked = 0;
    for (tab, url) in matching_tabs(connection, loaded).await? {
        let marking = async {
            let console = tab_console(connection, &tab).await?;
            evaluate(connection, &console, &mark).await
        };
        match timeout(PAGE_REFRESH_TIMEOUT, marking).await {
            // A tab about to be reloaded is counted then
            Ok(Ok(_marked)) => marked += usize::from(!loaded.is_reloaded_on(&url)),
            Ok(Err(error)) => tracing::warn!("RDP mark of a tab skipped: {error}"),
            Err(_elapsed) => tracing::warn!("a tab stopped answering"),
        }
    }
    Ok(marked)
}

/// The scripts the page's own world is handed: the manifest's, and those the extension injected
/// itself, which its ledger tells.
async fn page_copies<'refresh>(
    connection: &mut Connection,
    console: &str,
    refresh: &'refresh PageRefresh,
    url: &str,
) -> Result<Vec<&'refresh Script>> {
    let swap = &refresh.swap;
    let in_tab = refresh.frame_scripts(top_frame(url), None).page;
    let mut scripts: Vec<&Script> = refresh
        .page_scripts
        .iter()
        .filter(|script| in_tab.contains(&script.file.as_str()))
        .filter(|script| !swap.is_reloaded_for(&script.file))
        .collect();
    if !swap.is_ledger_kept() {
        return Ok(scripts);
    }
    evaluate(connection, console, &page_ledger(refresh)?).await?;
    for script in &refresh.injected_scripts {
        let is_running = evaluate(connection, console, &ledger::has(&script.file)?).await?;
        let is_present = is_running.get("result") == Some(&Value::Bool(true));
        if is_present {
            scripts.push(script);
        }
    }
    Ok(scripts)
}

/// Releases the copies the page's ledger knows of each script, all of them or all but the new one.
async fn release_old_copies(
    connection: &mut Connection,
    console: &str,
    scripts: &[&Script],
    is_new_kept: bool,
) -> Result<()> {
    for script in scripts {
        let keep = is_new_kept.then_some(script.copy.as_str());
        evaluate(
            connection,
            console,
            &ledger::release(Some(&script.file), keep)?,
        )
        .await?;
    }
    Ok(())
}

/// Hands the page's own world of the tab at `url` its scripts as the project's swap settings say.
pub(in crate::driver::rdp) async fn hand_over(
    connection: &mut Connection,
    console: &str,
    refresh: &PageRefresh,
    url: &str,
) -> Result<()> {
    let swap = &refresh.swap;
    let scripts = page_copies(connection, console, refresh, url).await?;
    let is_new_first = swap.order == SwapOrder::NewFirst;
    let is_ledger_kept = swap.is_ledger_kept();
    let is_released_before = is_ledger_kept && !is_new_first;
    if is_released_before {
        release_old_copies(connection, console, &scripts, false).await?;
    }
    if let Some(cleanup) = ledger::cleanup(&swap.cleanup_selectors)? {
        evaluate(connection, console, &cleanup).await?;
    }
    for script in &scripts {
        evaluate(connection, console, &script.source).await?;
    }
    let is_released_after = is_ledger_kept && is_new_first;
    if is_released_after {
        release_old_copies(connection, console, &scripts, true).await?;
    }
    for script in &scripts {
        for event in swap.replays_of(&script.file) {
            evaluate(connection, console, &ledger::replay(&script.copy, event)?).await?;
        }
    }
    Ok(())
}
