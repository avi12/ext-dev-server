//! A rebuilt manifest taken by the loaded add-on without a reinstall, from the parent process.
//! What Firefox does with a manifest as it starts an add-on is done again on the running one: the
//! manifest is read ([`reading`]), every process is handed it, a new policy taking the old one's
//! place where a key it was made with changed ([`policy`]), and each changed key's part of Firefox
//! is given the new value ([`parts`]).

mod parts;
mod policy;
mod reading;

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;
use crate::extension::manifest_change::firefox::Plan;

/// Puts the three parts together around the plan of `__PLAN__`.
const APPLY_EXPRESSION: &str = r#"(async plan => {
  const changed = new Set(plan.changed);
  const redefaulted = new Set(plan.redefaulted);
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.id === __OWN_ADDON__)?.extension;
  if (!extension) throw new Error("the add-on is not running");
  const load = module => ChromeUtils.importESModule("resource://gre/modules/" + module + ".sys.mjs");
  const url = path => (path ? new URL(path, extension.baseURL).href : "");
  const isPresent = (manifest, key) => manifest[key] !== null && manifest[key] !== undefined;
  __READING__
  __POLICY__
  __PARTS__
  return true;
})(__PLAN__)"#;

/// Has the add-on take what `plan` names from its manifest on disk.
pub(in crate::driver::rdp) async fn apply(connection: &Connection, plan: &Plan<'_>) -> Result<()> {
    let expression = APPLY_EXPRESSION
        .replace("__READING__", reading::SCRIPT)
        .replace("__POLICY__", policy::SCRIPT)
        .replace("__PARTS__", parts::SCRIPT)
        .replace("__PLAN__", &serde_json::to_string(plan)?);
    value_in_parent(connection, &expression).await?;
    Ok(())
}
