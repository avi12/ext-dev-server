//! What crosses the bindings: a relayed world's requests, and the expressions that run a call in
//! the background and hand back its answer or an event.

use serde::Deserialize;
use serde_json::Value;

use crate::error::{Error, Result};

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
}

impl Request {
    /// Reads a request, refusing a path that isn't an API member.
    pub(super) fn parse(payload: &str) -> Result<Self> {
        let request: Self = serde_json::from_str(payload)?;
        let (Self::Call { path, .. } | Self::Listen { path }) = &request;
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

/// An event the background relays.
#[derive(Debug, Deserialize)]
pub(super) struct Relayed {
    pub(super) path: String,
    #[serde(default)]
    pub(super) args: Vec<Value>,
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
