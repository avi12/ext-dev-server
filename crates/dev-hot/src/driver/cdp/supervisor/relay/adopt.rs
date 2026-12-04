//! The `runtime.onMessage` and `runtime.onConnect` listeners a context added before the dev server
//! hooked it: a background that was already running when the server attached, whose listeners no
//! hook saw being added, so a relayed world's messages would find no receiving end.

use serde_json::{json, Value};

use crate::driver::cdp::protocol::{ObjectReply, QueriedObjects, RemoteObject};
use crate::driver::cdp::supervisor::Shared;
use crate::error::{Error, Result};

/// Holds the handles of one adoption, released when it is done.
const ADOPT_OBJECT_GROUP: &str = "dev-relay-adopt";
/// Called on the array of a context's live functions: keeps in the relay's registry those
/// `runtime.onMessage` or `runtime.onConnect` holds, and answers how many it keeps.
const ADOPT_LISTENERS: &str = r"function () {
  const registry = globalThis.__devRelayRegistry;
  if (!registry) return 0;
  const events = { message: globalThis.chrome?.runtime?.onMessage, connect: globalThis.chrome?.runtime?.onConnect };
  for (const listener of this) {
    if (typeof listener !== 'function' || listener.isDevServerOwn) continue;
    for (const [kind, event] of Object.entries(events)) {
      try {
        if (event?.hasListener(listener)) registry[kind].add(listener);
      } catch {}
    }
  }
  return registry.message.size + registry.connect.size;
}";

fn handle_of(object: RemoteObject) -> Result<String> {
    object
        .object_id
        .ok_or_else(|| Error::Protocol("the context handed back no object".to_owned()))
}

async fn adopt(shared: &Shared, session: &str) -> Result<u64> {
    let prototype = shared
        .call(
            session,
            "Runtime.evaluate",
            json!({ "expression": "Function.prototype", "objectGroup": ADOPT_OBJECT_GROUP }),
        )
        .await?;
    let prototype: ObjectReply = serde_json::from_value(prototype)?;
    let parameters = json!({
        "prototypeObjectId": handle_of(prototype.result)?,
        "objectGroup": ADOPT_OBJECT_GROUP,
    });
    let functions = shared
        .call(session, "Runtime.queryObjects", parameters)
        .await?;
    let functions: QueriedObjects = serde_json::from_value(functions)?;
    let parameters = json!({
        "objectId": handle_of(functions.objects)?,
        "functionDeclaration": ADOPT_LISTENERS,
        "returnByValue": true,
    });
    let kept = shared
        .call(session, "Runtime.callFunctionOn", parameters)
        .await?;
    let kept: ObjectReply = serde_json::from_value(kept)?;
    Ok(kept
        .result
        .value
        .as_ref()
        .and_then(Value::as_u64)
        .unwrap_or_default())
}

/// Keeps the listeners the context of `session` already holds, after its relay helpers are in
/// place; returns how many it keeps.
pub(in crate::driver::cdp::supervisor) async fn adopt_listeners(
    shared: &Shared,
    session: &str,
) -> Result<u64> {
    let outcome = adopt(shared, session).await;
    let release = json!({ "objectGroup": ADOPT_OBJECT_GROUP });
    shared.notify(session, "Runtime.releaseObjectGroup", &release);
    outcome
}
