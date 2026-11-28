//! Turning developer mode on through the browser's own extensions page. Chrome disables an unpacked
//! extension while it is off, and it protects the preference: a value written into the profile's
//! files is reset.

use std::thread::sleep;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::browser::chromium::pipe::Conversation;
use crate::error::{Error, Result};

const EXTENSIONS_URL: &str = "chrome://extensions/";
/// False until the extensions page has its API.
const ENABLE_EXPRESSION: &str = r"globalThis.chrome?.developerPrivate
  ?.updateProfileConfiguration({ inDeveloperMode: true })
  .then(() => true) ?? false";
const ATTEMPTS: u32 = 100;
const RETRY_DELAY: Duration = Duration::from_millis(100);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Created {
    target_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attached {
    session_id: String,
}

impl Conversation {
    /// Opens the extensions page in the background and turns developer mode on there; returns the
    /// page's target, for the caller to close once another page keeps the window open.
    pub(super) fn open_extensions_page(&mut self) -> Result<String> {
        let parameters = json!({ "url": EXTENSIONS_URL, "background": true });
        let created = self.call(None, "Target.createTarget", parameters)?;
        Ok(serde_json::from_value::<Created>(created)?.target_id)
    }

    pub(super) fn enable_developer_mode(&mut self, target_id: &str) -> Result<()> {
        let parameters = json!({ "targetId": target_id, "flatten": true });
        let attached = self.call(None, "Target.attachToTarget", parameters)?;
        let Attached { session_id } = serde_json::from_value(attached)?;
        for _ in 0..ATTEMPTS {
            let parameters = json!({
                "expression": ENABLE_EXPRESSION,
                "awaitPromise": true,
                "returnByValue": true,
            });
            // The page may still be navigating, which fails the evaluation
            let evaluated = self.call(Some(&session_id), "Runtime.evaluate", parameters);
            let is_enabled = evaluated
                .is_ok_and(|reply| reply.pointer("/result/value") == Some(&Value::Bool(true)));
            if is_enabled {
                return Ok(());
            }
            sleep(RETRY_DELAY);
        }
        Err(Error::Browser(
            "its extensions page never offered developer mode".to_owned(),
        ))
    }
}
