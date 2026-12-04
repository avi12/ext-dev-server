//! The shapes of what Firefox answers, parsed where it arrives so the rest of the driver works
//! with types rather than picking JSON apart. Only the fields the driver reads are named.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};

/// What every packet is told apart by, borrowed from it. A reply carries no type.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(in crate::driver::rdp) struct Header<'packet> {
    pub(in crate::driver::rdp) from: Option<&'packet str>,
    #[serde(rename = "type")]
    pub(in crate::driver::rdp) kind: Option<&'packet str>,
    #[serde(rename = "resultID")]
    pub(in crate::driver::rdp) result_id: Option<&'packet str>,
}

impl<'packet> Header<'packet> {
    /// The header of `packet`; one that is no object has none.
    pub(in crate::driver::rdp) fn read(packet: &'packet Value) -> Self {
        Self::deserialize(packet).unwrap_or_default()
    }
}

/// The actor of an open tab.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(transparent)]
pub(in crate::driver::rdp) struct TabActor(String);

/// The actor of a web console, which evaluates in the context it belongs to.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(transparent)]
pub(in crate::driver::rdp) struct ConsoleActor(String);

/// The result of one console evaluation.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::rdp) struct Evaluation {
    /// A primitive as itself, an object as the grip Firefox holds it by.
    #[serde(default)]
    pub(in crate::driver::rdp) result: Value,
    #[serde(default)]
    exception_message: Value,
}

impl Evaluation {
    /// What the expression threw, in words.
    pub(in crate::driver::rdp) fn thrown(&self) -> Option<&str> {
        self.exception_message.as_str()
    }

    /// The evaluation, unless its expression threw.
    pub(in crate::driver::rdp) fn checked(self) -> Result<Self> {
        match self.thrown() {
            Some(thrown) => Err(Error::Protocol(thrown.to_owned())),
            None => Ok(self),
        }
    }

    pub(in crate::driver::rdp) fn is_true(&self) -> bool {
        self.result == Value::Bool(true)
    }

    /// The result when it is a string.
    pub(in crate::driver::rdp) fn text(&self) -> Option<&str> {
        self.result.as_str()
    }
}

/// The answer to `evaluateJSAsync`: the id its result will carry.
#[derive(Debug, Deserialize)]
pub(in crate::driver::rdp) struct EvaluationStarted {
    #[serde(rename = "resultID")]
    pub(in crate::driver::rdp) result_id: String,
}

/// `getRoot`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::rdp) struct Root {
    pub(in crate::driver::rdp) addons_actor: String,
    pub(in crate::driver::rdp) preference_actor: String,
}

/// An open tab, as `listTabs` lists it.
#[derive(Debug, Deserialize)]
pub(in crate::driver::rdp) struct Tab {
    pub(in crate::driver::rdp) actor: TabActor,
    #[serde(default)]
    pub(in crate::driver::rdp) url: String,
}

/// `listTabs`.
#[derive(Debug, Deserialize)]
pub(in crate::driver::rdp) struct Tabs {
    pub(in crate::driver::rdp) tabs: Vec<Tab>,
}

/// An actor that names a console.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::rdp) struct ConsoleHolder {
    pub(in crate::driver::rdp) console_actor: ConsoleActor,
}

/// `getTarget` of a tab: its top frame.
#[derive(Debug, Deserialize)]
pub(in crate::driver::rdp) struct TabTarget {
    pub(in crate::driver::rdp) frame: ConsoleHolder,
}

/// An actor known only by its name.
#[derive(Debug, Deserialize)]
pub(in crate::driver::rdp) struct Actor {
    pub(in crate::driver::rdp) actor: String,
}

/// `getProcess`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::rdp) struct Process {
    pub(in crate::driver::rdp) process_descriptor: Actor,
}

/// `getTarget` of a process descriptor.
#[derive(Debug, Deserialize)]
pub(in crate::driver::rdp) struct ProcessTarget {
    pub(in crate::driver::rdp) process: ConsoleHolder,
}

/// The descriptor actor of one of the browser's processes.
#[derive(Debug, Deserialize, Serialize)]
#[serde(transparent)]
pub(in crate::driver::rdp) struct DescriptorActor(String);

/// One process, as `listProcesses` lists it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::rdp) struct ListedProcess {
    pub(in crate::driver::rdp) actor: DescriptorActor,
    #[serde(default)]
    pub(in crate::driver::rdp) is_parent: bool,
}

/// `listProcesses`.
#[derive(Debug, Deserialize)]
pub(in crate::driver::rdp) struct Processes {
    pub(in crate::driver::rdp) processes: Vec<ListedProcess>,
}

/// An add-on, as `listAddons` lists it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::rdp) struct Addon {
    #[serde(default)]
    pub(in crate::driver::rdp) id: String,
    #[serde(default)]
    pub(in crate::driver::rdp) actor: Option<String>,
    #[serde(default, rename = "temporarilyInstalled")]
    pub(in crate::driver::rdp) is_temporarily_installed: bool,
    #[serde(default, rename = "manifestURL")]
    pub(in crate::driver::rdp) manifest_url: Option<String>,
}

/// `listAddons`.
#[derive(Debug, Deserialize)]
pub(in crate::driver::rdp) struct Addons {
    pub(in crate::driver::rdp) addons: Vec<Addon>,
}

/// A document the add-on's watcher announces.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::rdp) struct DocumentTarget {
    pub(in crate::driver::rdp) url: String,
    pub(in crate::driver::rdp) console_actor: ConsoleActor,
}

/// The watcher's `target-available-form` event.
#[derive(Debug, Deserialize)]
pub(in crate::driver::rdp) struct TargetAvailable {
    pub(in crate::driver::rdp) target: DocumentTarget,
}

/// An id, as an installed add-on is named.
#[derive(Debug, Deserialize)]
pub(in crate::driver::rdp) struct Identified {
    pub(in crate::driver::rdp) id: String,
}

/// `installTemporaryAddon`.
#[derive(Debug, Deserialize)]
pub(in crate::driver::rdp) struct Installed {
    pub(in crate::driver::rdp) addon: Identified,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::rdp::wire::replies::*;

    #[test]
    fn a_thrown_expression_is_an_error() -> Result<()> {
        let reply = json!({ "type": "evaluationResult", "exceptionMessage": "boom" });
        let evaluation: Evaluation = serde_json::from_value(reply)?;
        assert!(evaluation.checked().is_err());
        Ok(())
    }

    #[test]
    fn a_null_exception_is_none() -> Result<()> {
        let reply = json!({ "result": true, "exceptionMessage": null });
        let evaluation: Evaluation = serde_json::from_value(reply)?;
        assert!(evaluation.checked()?.is_true());
        Ok(())
    }
}
