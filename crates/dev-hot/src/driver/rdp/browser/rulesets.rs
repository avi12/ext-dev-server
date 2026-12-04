//! The add-on's static rulesets, whose files Firefox reads as it enables them: each enabled one
//! with a rebuilt file is disabled and enabled again. A disabled one reads its new file whenever the
//! extension enables it.

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;

/// Reads again the enabled rulesets built as one of `__FILES__`; how many those were.
const RELOAD_EXPRESSION: &str = r#"(async files => {
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.id === __OWN_ADDON__)?.extension;
  const resources = extension?.manifest.declarative_net_request?.rule_resources ?? [];
  const changed = resources
    .filter(resource => files.includes(resource.path.replace(extension.baseURI.spec, "").replace(/^\/+/, "")))
    .map(resource => resource.id);
  if (!changed.length) return 0;
  const { ExtensionDNRStore } = ChromeUtils.importESModule("resource://gre/modules/ExtensionDNRStore.sys.mjs");
  const { ExtensionDNR } = ChromeUtils.importESModule("resource://gre/modules/ExtensionDNR.sys.mjs");
  const enabled = ExtensionDNR.getRuleManager(extension).enabledStaticRulesetIds;
  const rereading = changed.filter(id => enabled.includes(id));
  if (!rereading.length) return 0;
  await ExtensionDNRStore.updateEnabledStaticRulesets(extension, { disableRulesetIds: rereading });
  await ExtensionDNRStore.updateEnabledStaticRulesets(extension, { enableRulesetIds: rereading });
  return rereading.length;
})(__FILES__)"#;

/// Has Firefox take in the rebuilt ruleset files among `changed`.
pub(in crate::driver::rdp) async fn reload(
    connection: &Connection,
    changed: &[String],
) -> Result<()> {
    let files = serde_json::to_string(changed)?;
    let expression = RELOAD_EXPRESSION.replace("__FILES__", &files);
    let read = value_in_parent(connection, &expression).await?;
    if let Some(count) = read.as_u64().filter(|count| *count > 0) {
        tracing::info!("read {count} rebuilt ruleset(s) again");
    }
    Ok(())
}
