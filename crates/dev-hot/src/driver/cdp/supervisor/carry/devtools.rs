//! `DevTools` windows, which the browser closes as it unloads an extension whose `devtools_page`
//! one of them holds. The tabs that were being inspected get them opened again.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::driver::cdp::supervisor::Shared;
use crate::error::Result;

const PAGE_TARGET: &str = "page";
const DEVTOOLS_PREFIX: &str = "devtools://";
const DEVTOOLS_PAGE_KEY: &str = "devtools_page";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Targets {
    target_infos: Vec<Listed>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    target_id: String,
    #[serde(rename = "type")]
    kind: String,
    url: String,
}

/// `Target.getDevToolsTarget`: the window inspecting a target, when one is.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Inspector {
    target_id: Option<String>,
}

async fn browser_call(shared: &Shared, method: &str, parameters: Value) -> Result<Value> {
    shared.connection.call(None, method, parameters).await
}

async fn is_inspected(shared: &Shared, tab: &str) -> bool {
    let parameters = json!({ "targetId": tab });
    let reply = browser_call(shared, "Target.getDevToolsTarget", parameters).await;
    reply
        .ok()
        .and_then(|reply| serde_json::from_value::<Inspector>(reply).ok())
        .is_some_and(|inspector| inspector.target_id.is_some())
}

/// The tabs with a `DevTools` window that a reload would close: none for an extension without a
/// `devtools_page`.
pub(super) async fn inspected(shared: &Shared) -> Result<Vec<String>> {
    let has_devtools_page = shared
        .state()
        .loaded
        .manifest
        .get(DEVTOOLS_PAGE_KEY)
        .is_some();
    if !has_devtools_page {
        return Ok(Vec::new());
    }
    let reply = browser_call(shared, "Target.getTargets", json!({})).await?;
    let Targets { target_infos } = serde_json::from_value(reply)?;
    let tabs = target_infos
        .into_iter()
        .filter(|target| target.kind == PAGE_TARGET && !target.url.starts_with(DEVTOOLS_PREFIX));
    let mut found = Vec::new();
    for tab in tabs {
        if is_inspected(shared, &tab.target_id).await {
            found.push(tab.target_id);
        }
    }
    Ok(found)
}

/// Opens `DevTools` again on each of `tabs` the reload left without it.
pub(super) async fn reopen(shared: &Shared, tabs: &[String]) {
    for tab in tabs {
        if is_inspected(shared, tab).await {
            continue;
        }
        let parameters = json!({ "targetId": tab });
        match browser_call(shared, "Target.openDevTools", parameters).await {
            Ok(_) => tracing::info!("Opened DevTools again, which the reload had closed"),
            // An older browser has no such method, and a closed tab needs none
            Err(error) => tracing::warn!("DevTools was not opened again: {error}"),
        }
    }
}
