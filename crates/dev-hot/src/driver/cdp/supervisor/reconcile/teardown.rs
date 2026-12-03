//! Taking the relayed worlds out when the dev server stops, so none outlives it: the binding they
//! call reaches no one once it is gone, and their calls would never settle.

use futures_util::future::join_all;
use serde_json::json;

use crate::driver::cdp::access::http;
use crate::driver::cdp::access::target::CdpTarget;
use crate::driver::cdp::session::frames::WorldKind;
use crate::driver::cdp::session::Session;
use crate::driver::cdp::supervisor::reconcile::frame::{
    all_scripts, stop_expressions, RETIRE_RELAY,
};
use crate::driver::cdp::supervisor::relay::RESET_EXPRESSION;
use crate::driver::cdp::supervisor::{Relay, Shared};
use crate::error::Result;
use crate::extension::content_scripts::World;

const TARGETS_PATH: &str = "/json/list";
/// Sends what the background sends the relayed tabs to the browser again.
const UNROUTE_TABS: &str = "globalThis.__devRelayTabs = new Set()";

async fn retire(url: &str, relays: &[&Relay], stops: &[String]) -> Result<()> {
    let mut inspector = Session::open(url).await?;
    let outcome = async {
        for relay in relays {
            inspector
                .shut_down_world(relay.context_id, stops, WorldKind::Linked)
                .await?;
            inspector.run_in(relay.context_id, RESET_EXPRESSION).await?;
            inspector.run_in(relay.context_id, RETIRE_RELAY).await?;
        }
        Ok(())
    }
    .await;
    inspector.close().await;
    outcome
}

/// Stops the scripts of every relayed world and takes its `chrome` out, and has a running
/// background send to the tabs the browser's own way again; returns how many worlds were retired.
pub(in crate::driver::cdp::supervisor) async fn tear_down(shared: &Shared) -> usize {
    let (relays, documents, loaded, worker) = {
        let mut state = shared.state();
        state.tab_ids.clear();
        let worker = state.worker.clone().filter(|_| state.is_worker_ready);
        (
            std::mem::take(&mut state.relays),
            state.documents.clone(),
            std::sync::Arc::clone(&state.loaded),
            worker,
        )
    };
    if let Some(worker) = worker {
        let parameters = json!({ "expression": UNROUTE_TABS });
        shared
            .call(&worker, "Runtime.evaluate", parameters)
            .await
            .ok();
    }
    let Ok(list) = http::get(&shared.endpoint, TARGETS_PATH).await else {
        return 0;
    };
    let targets: Vec<CdpTarget> = serde_json::from_str(&list).unwrap_or_default();
    let stops = stop_expressions(
        all_scripts(&loaded, World::Isolated),
        shared.extension.id.as_str(),
    );
    let stops = &stops;
    let retiring = documents.iter().filter_map(|(session, target_id)| {
        let of_session: Vec<&Relay> = relays
            .iter()
            .filter(|relay| relay.session == *session)
            .collect();
        let target = targets.iter().find(|target| target.id.0 == *target_id);
        let url = target
            .and_then(CdpTarget::debugger_url)
            .filter(|_| !of_session.is_empty())?;
        Some(async move {
            match retire(url, &of_session, stops).await {
                Ok(()) => of_session.len(),
                Err(error) => {
                    tracing::debug!("a relayed world was left as it was: {error}");
                    0
                }
            }
        })
    });
    join_all(retiring).await.into_iter().sum()
}
