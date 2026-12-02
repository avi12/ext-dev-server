//! Host permissions the manifest gained since the running build. Firefox grants a manifest's
//! origins on a first install alone, so a match added later never runs after a reinstall.

use serde_json::Value;

use crate::driver::rdp::browser::process_script::value_in_parent;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;

/// Grants the running add-on each origin `__MANIFEST__` asks for that its own manifest didn't, so
/// the build about to be installed starts with them. An origin it already asked for is left as it
/// is, revoked or not. Answers the origins granted.
const GRANT_EXPRESSION: &str = r#"(async () => {
  const manifest = __MANIFEST__;
  const extension = WebExtensionPolicy.getActiveExtensions()
    .find(policy => policy.temporarilyInstalled)?.extension;
  if (!extension || manifest.manifest_version < 3) return [];
  const asked = new Set(extension.getManifestOrigins());
  const wanted = [
    ...(manifest.host_permissions ?? []),
    ...(manifest.content_scripts ?? []).flatMap(script => script.matches ?? [])
  ];
  const origins = [...new Set(wanted)].filter(origin => !asked.has(origin));
  if (!origins.length) return origins;
  const { ExtensionPermissions } = ChromeUtils.importESModule("resource://gre/modules/ExtensionPermissions.sys.mjs");
  await ExtensionPermissions.add(extension.id, { permissions: [], origins }, extension);
  return origins;
})()"#;

/// Before an install: grants the origins `manifest`, the build to be installed, adds.
pub(in crate::driver::rdp) async fn grant_added(
    connection: &mut Connection,
    manifest: &Value,
) -> Result<()> {
    let expression = GRANT_EXPRESSION.replace("__MANIFEST__", &manifest.to_string());
    let granted = value_in_parent(connection, &expression).await?;
    let added = granted.as_array().into_iter().flatten();
    let origins: Vec<&str> = added.filter_map(Value::as_str).collect();
    if !origins.is_empty() {
        tracing::info!("granted the added host permissions: {}", origins.join(", "));
    }
    Ok(())
}
