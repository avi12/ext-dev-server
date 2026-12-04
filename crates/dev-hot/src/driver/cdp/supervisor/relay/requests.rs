//! What crosses the bindings: a relayed world's requests, and the expressions that run a call in
//! the background and hand back its answer or an event.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::driver::cdp::supervisor::Relay;
use crate::error::{Error, Result};

/// The frame id every tab's top frame has.
const TOP_FRAME: i64 = 0;

/// The requests that carry messages and ports to the background.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) enum MessagingKind {
    /// `runtime.sendMessage`.
    Message,
    Connect,
    PortMessage,
    PortDisconnect,
    TabAnswer,
}

/// One messaging request: what it is, the id its answer carries, and the whole of it as it came,
/// handed to the background untouched.
#[derive(Debug, PartialEq)]
pub(super) struct Messaging {
    pub(super) kind: MessagingKind,
    pub(super) id: Option<u64>,
    pub(super) payload: Value,
}

/// The fields of a messaging request the dev server itself reads.
#[derive(Deserialize)]
struct MessagingHeader {
    kind: MessagingKind,
    id: Option<u64>,
}

/// Whether `path` names an extension API member: dot-separated identifiers, nothing else, since it
/// is written into the background's code.
fn is_api_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('.').all(|key| {
            let mut chars = key.chars();
            chars
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic())
                && chars.all(|letter| letter.is_ascii_alphanumeric() || letter == '_')
        })
}

/// One request of a relayed world.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(super) enum Request {
    /// An API call, answered by its id.
    Call {
        id: u64,
        path: String,
        #[serde(default)]
        args: Vec<Value>,
    },
    /// The first listener of an event.
    Listen { path: String },
    /// A message, a port's traffic, or an answer to a message the background sent the tab.
    #[serde(skip_deserializing)]
    Messaging(Messaging),
}

impl Request {
    /// Reads a request, refusing a path that isn't an API member.
    pub(super) fn parse(payload: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(payload)?;
        if let Ok(MessagingHeader { kind, id }) = MessagingHeader::deserialize(&value) {
            return Ok(Self::Messaging(Messaging {
                kind,
                id,
                payload: value,
            }));
        }
        let request: Self = serde_json::from_value(value)?;
        let path = match &request {
            Self::Call { path, .. } | Self::Listen { path } => path,
            Self::Messaging(_) => return Ok(request),
        };
        if !is_api_path(path) {
            return Err(Error::Protocol(format!("not an extension API: {path}")));
        }
        Ok(request)
    }
}

/// The background-side expression of an API call.
pub(super) fn call_expression(path: &str, args: &[Value]) -> Result<String> {
    Ok(format!(
        "__devRelayCall({}, {})",
        serde_json::to_string(path)?,
        serde_json::to_string(args)?
    ))
}

/// The background-side expression that follows an event.
pub(super) fn listen_expression(path: &str) -> Result<String> {
    Ok(format!(
        "__devRelayListen({})",
        serde_json::to_string(path)?
    ))
}

/// The background-side expression that hands it a relayed world's messaging `request`, told where
/// it came from.
pub(super) fn inbound_expression(request: &Value, relay: &Relay) -> Result<String> {
    let mut request = request.clone();
    if let Value::Object(fields) = &mut request {
        fields.insert("relay".to_owned(), json!(relay.key()));
        fields.insert("tab".to_owned(), json!(relay.tab_id));
        fields.insert("isTop".to_owned(), json!(relay.is_top));
        fields.insert("frame".to_owned(), json!(relay.extension_frame));
    }
    Ok(format!(
        "__devRelayInbound({})",
        serde_json::to_string(&request)?
    ))
}

/// The background-side expression that tells it how many relayed worlds message `id` reached.
pub(super) fn delivered_expression(id: &Value, count: usize) -> Result<String> {
    let request = json!({ "kind": "tabCount", "messageId": id, "count": count });
    Ok(format!(
        "__devRelayInbound({})",
        serde_json::to_string(&request)?
    ))
}

/// The relayed-world expression that answers call `id`.
pub(super) fn answer_expression(
    id: u64,
    outcome: &std::result::Result<Value, String>,
) -> Result<String> {
    let (error, value) = match outcome {
        Ok(value) => (Value::Null, value.clone()),
        Err(message) => (Value::from(message.as_str()), Value::Null),
    };
    Ok(format!(
        "globalThis.__devRelayAnswer?.({id}, {}, {})",
        serde_json::to_string(&error)?,
        serde_json::to_string(&value)?
    ))
}

/// An event the background relays: to every relayed world, or to one (`relay`), or to the
/// relayed worlds of one tab (`tab`, one frame of it alone with `frame_id`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Relayed {
    pub(super) path: String,
    #[serde(default)]
    pub(super) args: Vec<Value>,
    #[serde(default)]
    pub(super) relay: Option<String>,
    #[serde(default)]
    pub(super) tab: Option<i64>,
    #[serde(default)]
    pub(super) frame_id: Option<i64>,
}

impl Relayed {
    /// Whether `relay` is one the event is for.
    pub(super) fn is_for(&self, relay: &Relay) -> bool {
        if let Some(key) = &self.relay {
            return *key == relay.key();
        }
        let Some(tab) = self.tab else {
            return true;
        };
        // A frame whose id was never learned takes what is meant for any frame but the top one
        let is_frame = match self.frame_id {
            None => true,
            Some(TOP_FRAME) => relay.is_top,
            Some(frame) => relay
                .extension_frame
                .map_or(!relay.is_top, |known| known == frame),
        };
        relay.tab_id == Some(tab) && is_frame
    }
}

/// The relayed-world expression that hands it an event.
pub(super) fn emit_expression(event: &Relayed) -> Result<String> {
    Ok(format!(
        "globalThis.__devRelayEmit?.({}, {})",
        serde_json::to_string(&event.path)?,
        serde_json::to_string(&event.args)?
    ))
}

/// Drops the listeners a stopped copy left in a relayed world's `chrome`.
pub(in crate::driver::cdp::supervisor) const RESET_EXPRESSION: &str =
    "globalThis.__devRelayReset?.()";

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::cdp::supervisor::relay::requests::*;

    #[test]
    fn only_api_paths_are_relayed() {
        assert!(Request::parse(
            r#"{"kind":"call","id":1,"path":"storage.local.get","args":[null]}"#
        )
        .is_ok());
        for path in [
            "",
            "storage..get",
            "storage.local.get(1)",
            "a;alert(1)",
            "1x",
        ] {
            let payload = json!({"kind": "listen", "path": path}).to_string();
            assert!(Request::parse(&payload).is_err(), "{path} was accepted");
        }
    }

    const CONTEXT: u64 = 3;
    const TAB: i64 = 9;
    const FRAME: i64 = 5;

    #[test]
    fn messaging_requests_pass_through_and_events_find_their_worlds() -> Result<()> {
        let request = Request::parse(r#"{"kind":"message","id":1,"message":{"a":1}}"#)?;
        assert!(matches!(request, Request::Messaging(_)));
        let relay = Relay {
            session: "s".to_owned(),
            frame_id: "f".to_owned(),
            context_id: CONTEXT,
            tab_id: Some(TAB),
            extension_frame: Some(FRAME),
            is_top: false,
        };
        let event = |text: &str| serde_json::from_str::<Relayed>(text);
        assert!(event(r#"{"path":"__port","relay":"s/3"}"#)?.is_for(&relay));
        assert!(!event(r#"{"path":"__port","relay":"s/4"}"#)?.is_for(&relay));
        assert!(event(r#"{"path":"__tabMessage","tab":9}"#)?.is_for(&relay));
        assert!(!event(r#"{"path":"__tabMessage","tab":9,"frameId":0}"#)?.is_for(&relay));
        assert!(event(r#"{"path":"__tabMessage","tab":9,"frameId":5}"#)?.is_for(&relay));
        assert!(!event(r#"{"path":"__tabMessage","tab":9,"frameId":4}"#)?.is_for(&relay));
        assert!(event(r#"{"path":"runtime.onInstalled"}"#)?.is_for(&relay));
        let inbound = inbound_expression(&json!({"kind": "message"}), &relay)?;
        assert!(inbound.contains(r#""relay":"s/3""#) && inbound.contains(r#""tab":9"#));
        Ok(())
    }

    #[test]
    fn answers_carry_either_a_value_or_an_error() -> Result<()> {
        assert_eq!(
            answer_expression(2, &Ok(json!({"a": 1})))?,
            r#"globalThis.__devRelayAnswer?.(2, null, {"a":1})"#
        );
        assert_eq!(
            answer_expression(3, &Err("no".to_owned()))?,
            r#"globalThis.__devRelayAnswer?.(3, "no", null)"#
        );
        Ok(())
    }
}
