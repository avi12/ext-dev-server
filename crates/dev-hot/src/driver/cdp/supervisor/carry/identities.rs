//! What the extension calls each frame its content scripts are linked in: its tab id and frame
//! id. The protocol names neither, and a frame a reload cuts off can't ask any more, so just
//! before the reload each linked world sends one message and the old background notes its sender.
//! The extension's own `onMessage` listeners are set aside meanwhile, so they never see it; its
//! open pages hear it, and are about to close.

use std::collections::HashMap;

use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::timeout;

use crate::driver::cdp::access::http;
use crate::driver::cdp::access::target::CdpTarget;
use crate::driver::cdp::session::Session;
use crate::driver::cdp::supervisor::relay::remember_tab;
use crate::driver::cdp::supervisor::wire::protocol::Evaluate;
use crate::driver::cdp::supervisor::Shared;
use crate::driver::PAGE_REFRESH_TIMEOUT;
use crate::error::Result;

const TARGETS_PATH: &str = "/json/list";
/// Notes the sender of each frame that tells who it is, until `__devFrames` puts the extension's
/// listeners back and answers with what was noted.
const COLLECT: &str = r"(() => {
  const event = chrome.runtime.onMessage;
  const kept = [...(globalThis.__devRelayRegistry?.message ?? [])];
  kept.forEach(listener => event.removeListener(listener));
  const found = {};
  const collect = (message, sender, respond) => {
    const frame = message?.__devFrame;
    if (frame === undefined || !sender.tab) return;
    found[frame] = { tabId: sender.tab.id, frameId: sender.frameId };
    respond(true);
  };
  event.addListener(collect);
  globalThis.__devFrames = () => {
    event.removeListener(collect);
    kept.forEach(listener => event.addListener(listener));
    return found;
  };
})()";
const COLLECTED: &str = "globalThis.__devFrames()";

/// What the extension calls one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct FrameIdentity {
    pub(in crate::driver::cdp::supervisor) tab_id: i64,
    pub(in crate::driver::cdp::supervisor) frame_id: i64,
}

/// Has every linked world of one document send its message.
async fn announce(shared: &Shared, session: &str, url: &str) -> Result<()> {
    let extension = &shared.extension;
    let mut inspector = Session::open(url).await?;
    let frames = inspector
        .frame_worlds(&extension.name, &extension.origin)
        .await;
    inspector.close().await;
    let announcing = frames?.into_iter().filter_map(|frame| {
        let linked = frame
            .extension
            .iter()
            .find(|(context, is_linked)| *is_linked && !frame.relayed.contains(context))
            .map(|&(context, _)| context)?;
        let message = json!({ "__devFrame": frame.frame_id });
        Some(async move {
            let expression = format!("chrome.runtime.sendMessage({message}).catch(() => null)");
            let evaluation = Evaluate::new(&expression).in_context(linked);
            shared.evaluate(session, &evaluation).await
        })
    });
    for outcome in join_all(announcing).await {
        if let Err(error) = outcome {
            tracing::debug!("a frame did not tell who it is: {error}");
        }
    }
    Ok(())
}

async fn announce_all(shared: &Shared) -> Result<()> {
    let list = http::get(&shared.endpoint, TARGETS_PATH).await?;
    let targets: Vec<CdpTarget> = serde_json::from_str(&list)?;
    let documents = shared.state().documents.clone();
    let announcing = documents.into_iter().filter_map(|(session, target_id)| {
        let target = targets.iter().find(|target| target.id.0 == target_id)?;
        let is_web = !target.url.starts_with(&shared.extension.origin);
        let url = target.debugger_url().filter(|_| is_web)?.to_owned();
        Some(async move {
            let announced = timeout(PAGE_REFRESH_TIMEOUT, announce(shared, &session, &url)).await;
            if let Ok(Err(error)) = announced {
                tracing::debug!("a tab's frames did not tell who they are: {error}");
            }
        })
    });
    join_all(announcing).await;
    Ok(())
}

/// Which document session each frame id was found through, so its tab is remembered for the page.
fn remember(shared: &Shared, frames: &HashMap<String, FrameIdentity>) {
    let documents = shared.state().documents.clone();
    for (session, target_id) in documents {
        // A page's target is named by its top frame's id
        if let Some(identity) = frames.get(&target_id) {
            remember_tab(shared, &session, identity.tab_id);
        }
    }
}

async fn collect(shared: &Shared, worker: &str) -> Result<HashMap<String, FrameIdentity>> {
    shared.evaluate(worker, &Evaluate::new(COLLECT)).await?;
    let announced = announce_all(shared).await;
    // Asked whatever happened above, since it puts the listeners back
    let found: Value = shared.evaluate(worker, &Evaluate::new(COLLECTED)).await?;
    announced?;
    Ok(serde_json::from_value(found)?)
}

/// What the background at `worker` calls every linked frame, by the browser's frame id.
pub(super) async fn learn(shared: &Shared, worker: &str) -> HashMap<String, FrameIdentity> {
    let frames = collect(shared, worker).await.unwrap_or_else(|error| {
        tracing::warn!("relayed frames are told apart without their ids: {error}");
        HashMap::new()
    });
    remember(shared, &frames);
    frames
}
