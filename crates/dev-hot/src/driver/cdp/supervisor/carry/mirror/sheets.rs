//! The stylesheet files the extension inserted (`scripting.insertCSS`). A document keeps the text
//! it was given, so a rebuilt file is taken out and inserted again, by the background, into the
//! very documents it was inserted into.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Called with the insertions to renew: each is removed and inserted again, document by document,
/// since one that is gone fails alone. Answers how many were renewed.
const RENEW: &str = r"(async insertions => {
  let renewed = 0;
  for (const { tabId, documentIds, files, origin } of insertions) {
    for (const documentId of documentIds) {
      const injection = { target: { tabId, documentIds: [documentId] }, files, ...(origin && { origin }) };
      try {
        await chrome.scripting.removeCSS(injection);
        await chrome.scripting.insertCSS(injection);
        renewed++;
      } catch {}
    }
  }
  return renewed;
})";

/// One insertion of stylesheet files, as the extension's own context reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::driver::cdp::supervisor) struct Insertion {
    tab_id: i64,
    #[serde(default)]
    document_ids: Vec<String>,
    files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
}

impl Insertion {
    fn is_same_sheet(&self, other: &Self) -> bool {
        self.tab_id == other.tab_id && self.files == other.files && self.origin == other.origin
    }

    fn names(&self, changed: &[String]) -> bool {
        self.files.iter().any(|file| {
            changed
                .iter()
                .any(|one| one == file.trim_start_matches('/'))
        })
    }
}

/// Every insertion standing.
#[derive(Debug, Default)]
pub(in crate::driver::cdp::supervisor) struct Insertions(Vec<Insertion>);

impl Insertions {
    pub(super) fn add(&mut self, added: Insertion) {
        let known = self.0.iter_mut().find(|known| known.is_same_sheet(&added));
        let Some(known) = known else {
            self.0.push(added);
            return;
        };
        for document in added.document_ids {
            if !known.document_ids.contains(&document) {
                known.document_ids.push(document);
            }
        }
    }

    pub(super) fn remove(&mut self, removed: &Insertion) {
        self.0.retain(|known| !known.is_same_sheet(removed));
    }

    /// The statement that renews every insertion naming one of `changed`, when any does.
    pub(in crate::driver::cdp::supervisor) fn renewal(
        &self,
        changed: &[String],
    ) -> serde_json::Result<Option<String>> {
        let stale: Vec<&Insertion> = self.0.iter().filter(|one| one.names(changed)).collect();
        if stale.is_empty() {
            return Ok(None);
        }
        let stale: Value = serde_json::to_value(stale)?;
        Ok(Some(format!("{RENEW}({stale})")))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::driver::cdp::supervisor::carry::mirror::sheets::{Insertion, Insertions};

    #[test]
    fn a_changed_file_renews_the_insertions_naming_it() -> serde_json::Result<()> {
        let insertion = |document: &str| -> serde_json::Result<Insertion> {
            let value = json!({ "tabId": 1, "documentIds": [document], "files": ["/a.css"] });
            serde_json::from_value(value)
        };
        let mut insertions = Insertions::default();
        insertions.add(insertion("x")?);
        insertions.add(insertion("y")?);
        let renewal = insertions
            .renewal(&["a.css".to_owned()])?
            .unwrap_or_default();
        assert!(renewal.contains(r#""documentIds":["x","y"]"#), "{renewal}");
        assert_eq!(insertions.renewal(&["b.css".to_owned()])?, None);
        insertions.remove(&insertion("x")?);
        assert_eq!(insertions.renewal(&["a.css".to_owned()])?, None);
        Ok(())
    }
}
