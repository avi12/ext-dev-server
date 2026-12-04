//! An expression run on the browser's extensions page, in a background tab closed again: the one
//! place its `developerPrivate` API answers.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::backoff::Backoff;
use crate::driver::cdp::protocol::CreatedTarget;
use crate::driver::cdp::supervisor::wire::protocol::Evaluate;
use crate::driver::cdp::supervisor::Shared;
use crate::error::{Error, Result};

const EXTENSIONS_URL: &str = "chrome://extensions/";
const READY_EXPRESSION: &str = "Boolean(globalThis.chrome?.developerPrivate)";
const READY_ATTEMPTS: u32 = 20;
const READY_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttachReply {
    session_id: String,
}

/// What `expression` resolves to there.
pub(super) async fn evaluate(shared: &Shared, expression: &str) -> Result<Value> {
    let parameters = json!({ "url": EXTENSIONS_URL, "background": true });
    let reply = shared
        .connection
        .call(None, "Target.createTarget", parameters)
        .await?;
    let CreatedTarget { target_id } = serde_json::from_value(reply)?;
    let value = evaluate_in(shared, &target_id, expression).await;
    let closed = shared
        .connection
        .call(None, "Target.closeTarget", json!({ "targetId": target_id }))
        .await;
    if let Err(error) = closed {
        tracing::debug!("the extensions page was not closed: {error}");
    }
    value
}

async fn evaluate_in(shared: &Shared, target: &str, expression: &str) -> Result<Value> {
    let parameters = json!({ "targetId": target, "flatten": true });
    let reply = shared
        .connection
        .call(None, "Target.attachToTarget", parameters)
        .await?;
    let AttachReply { session_id } = serde_json::from_value(reply)?;
    let mut backoff = Backoff::new(READY_INTERVAL);
    for _ in 0..READY_ATTEMPTS {
        let ready = shared
            .evaluate(&session_id, &Evaluate::new(READY_EXPRESSION))
            .await;
        if matches!(ready, Ok(Value::Bool(true))) {
            return shared
                .evaluate(&session_id, &Evaluate::new(expression))
                .await;
        }
        backoff.wait().await;
    }
    Err(Error::Timeout("the browser's extensions page"))
}
