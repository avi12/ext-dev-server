//! The page's own world of each tab, the one world the web console reaches. Its ledger has to be
//! there before the extension's first copy runs, or that copy is never known and so never
//! released: a hook in every content process installs it in each matching document as the document
//! is created, before any script runs, and the tabs open when the hook arrives get it through their
//! web console. Before a reinstall, which makes the extension start new copies in every open tab,
//! the copies already there are released.

use std::collections::BTreeSet;

use futures_util::future::join_all;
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
async fn hook_new_documents(connection: &Connection, refresh: &PageRefresh) -> Result<()> {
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
    connection: &Connection,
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
    connection: &Connection,
    tab: &str,
) -> Result<String> {
    let target = connection
        .request(json!({ "to": tab, "type": "getTarget" }))
        .await?;
    text_at(&target, "/frame/consoleActor")
}

/// Runs `expressions` one after another in a single evaluation, each as its own step: one that
/// throws leaves the next to run, as separate evaluations did. Nothing is sent for none.
async fn evaluate_in_order(
    connection: &Connection,
    console: &str,
    expressions: &[String],
) -> Result<()> {
    if expressions.is_empty() {
        return Ok(());
    }
    let mut steps = String::new();
    for expression in expressions {
        steps.push_str("try { ");
        steps.push_str(expression);
        steps.push_str("\n; } catch {}\n");
    }
    evaluate(connection, console, &steps).await.map(drop)
}

/// Installs the ledger in one open tab and releases the copies it knows of the extension's
/// page-world files.
async fn release_tab(
    connection: &Connection,
    tab: &str,
    refresh: &PageRefresh,
    files: &BTreeSet<&str>,
) -> Result<()> {
    let console = tab_console(connection, tab).await?;
    evaluate(connection, &console, &page_ledger(refresh)?).await?;
    let releases = files
        .iter()
        .map(|file| ledger::release(Some(file), None))
        .collect::<Result<Vec<_>>>()?;
    evaluate_in_order(connection, &console, &releases).await
}

/// Readies the open tabs' own worlds for an install of `loaded`, when they keep a ledger: new
/// documents get one from the hook, open ones from their console, and the copies the extension
/// started before are released, since the install starts new ones.
pub(in crate::driver::rdp) async fn prepare_install(
    connection: &Connection,
    loaded: &PageRefresh,
) -> Result<()> {
    if !loaded.swap.is_ledger_kept() {
        return Ok(());
    }
    if let Err(error) = hook_new_documents(connection, loaded).await {
        tracing::warn!("new pages get no ledger before the extension's scripts: {error}");
    }
    let files = page_world_files(loaded);
    let tabs = matching_tabs(connection, loaded).await?;
    let releasing = tabs.iter().map(|(tab, _url)| {
        timeout(
            PAGE_REFRESH_TIMEOUT,
            release_tab(connection, tab, loaded, &files),
        )
    });
    for outcome in join_all(releasing).await {
        match outcome {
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
    connection: &Connection,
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
    let tabs = matching_tabs(connection, loaded).await?;
    let marking = tabs.iter().map(|(tab, url)| {
        let mark = &mark;
        async move {
            let marking = async {
                let console = tab_console(connection, tab).await?;
                evaluate(connection, &console, mark).await
            };
            match timeout(PAGE_REFRESH_TIMEOUT, marking).await {
                // A tab about to be reloaded is counted then
                Ok(Ok(_marked)) => return usize::from(!loaded.is_reloaded_on(url)),
                Ok(Err(error)) => tracing::warn!("RDP mark of a tab skipped: {error}"),
                Err(_elapsed) => tracing::warn!("a tab stopped answering"),
            }
            0
        }
    });
    let marked = join_all(marking).await.into_iter().sum();
    Ok(marked)
}

/// The scripts the page's own world is handed: the manifest's, and those the extension injected
/// itself, which its ledger tells.
async fn page_copies<'refresh>(
    connection: &Connection,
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
    if refresh.injected_scripts.is_empty() {
        return Ok(scripts);
    }
    // One evaluation answers for every injected script, one `1` or `0` each, in order
    let lookups = refresh
        .injected_scripts
        .iter()
        .map(|script| {
            let has = ledger::has(&script.file)?;
            Ok(format!(
                "(() => {{ try {{ return ({has}\n) === true; }} catch {{ return false; }} }})()"
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let answer = format!("[{}].map(Number).join(\"\")", lookups.join(", "));
    let reply = evaluate(connection, console, &answer).await?;
    let present = reply
        .get("result")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let running = refresh
        .injected_scripts
        .iter()
        .zip(present.chars())
        .filter(|(_script, flag)| *flag == '1')
        .map(|(script, _flag)| script);
    scripts.extend(running);
    Ok(scripts)
}

/// Releases the copies the page's ledger knows of each script, all of them or all but the new one.
async fn release_old_copies(
    connection: &Connection,
    console: &str,
    scripts: &[&Script],
    is_new_kept: bool,
) -> Result<()> {
    let releases = scripts
        .iter()
        .map(|script| {
            let keep = is_new_kept.then_some(script.copy.as_str());
            ledger::release(Some(&script.file), keep)
        })
        .collect::<Result<Vec<_>>>()?;
    evaluate_in_order(connection, console, &releases).await
}

/// Hands the page's own world of the tab at `url` its scripts as the project's swap settings say.
pub(in crate::driver::rdp) async fn hand_over(
    connection: &Connection,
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
    let replays = scripts
        .iter()
        .flat_map(|script| {
            swap.replays_of(&script.file)
                .map(|event| ledger::replay(&script.copy, event))
        })
        .collect::<Result<Vec<_>>>()?;
    evaluate_in_order(connection, console, &replays).await
}
