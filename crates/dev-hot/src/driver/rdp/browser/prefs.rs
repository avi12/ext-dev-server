//! Firefox's preferences over RDP, through the root's preference actor. Used on a browser whose
//! profile the dev server doesn't own, where nothing can be written to `user.js`: a pref is set for
//! the session and put back afterwards.

use serde_json::{json, Value};

use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::wire::replies::Root;
use crate::driver::rdp::{RdpClient, ROOT_ACTOR};
use crate::error::{Error, Result};

/// A preference's value, typed the way Firefox stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrefValue {
    /// A boolean preference.
    Bool(bool),
    /// A string preference.
    Char(String),
}

impl PrefValue {
    /// The preference actor's method suffix for this type.
    const fn method_suffix(&self) -> &'static str {
        match self {
            Self::Bool(_) => "BoolPref",
            Self::Char(_) => "CharPref",
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Bool(value) => Value::Bool(*value),
            Self::Char(value) => Value::String(value.clone()),
        }
    }

    /// `value` read as a preference of the same type as `self`.
    fn same_kind(&self, value: &Value) -> Option<Self> {
        match self {
            Self::Bool(_) => value.as_bool().map(Self::Bool),
            Self::Char(_) => value.as_str().map(|text| Self::Char(text.to_owned())),
        }
    }
}

async fn preference_actor(connection: &Connection) -> Result<String> {
    let root: Root = connection
        .query(json!({ "to": ROOT_ACTOR, "type": "getRoot" }))
        .await?;
    Ok(root.preference_actor)
}

impl RdpClient {
    /// Sets `name` to `value` and returns what it held before, or `None` when it had no value.
    pub async fn replace_pref(&self, name: &str, value: &PrefValue) -> Result<Option<PrefValue>> {
        let connection = Connection::open(self.port).await?;
        let actor = preference_actor(&connection).await?;
        let suffix = value.method_suffix();
        let read = json!({ "to": actor, "type": format!("get{suffix}"), "value": name });
        // Firefox answers a read of a pref that has no value at all with an error
        let previous = match connection.request(read).await {
            Ok(reply) => reply.get("value").and_then(|held| value.same_kind(held)),
            Err(Error::Protocol(_)) => None,
            Err(error) => return Err(error),
        };
        let write = json!({
            "to": actor,
            "type": format!("set{suffix}"),
            "name": name,
            "value": value.to_json(),
        });
        connection.request(write).await?;
        Ok(previous)
    }

    /// Puts `name` back to `previous`, or clears it when it had no value.
    pub async fn restore_pref(&self, name: &str, previous: Option<&PrefValue>) -> Result<()> {
        let connection = Connection::open(self.port).await?;
        let actor = preference_actor(&connection).await?;
        let request = previous.map_or_else(
            || json!({ "to": actor, "type": "clearUserPref", "name": name }),
            |value| {
                json!({
                    "to": actor,
                    "type": format!("set{}", value.method_suffix()),
                    "name": name,
                    "value": value.to_json(),
                })
            },
        );
        connection.request(request).await?;
        Ok(())
    }
}
