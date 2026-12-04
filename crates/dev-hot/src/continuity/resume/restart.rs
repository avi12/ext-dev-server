//! Jobs started again after an extension reload. The background records the messages that start
//! them; before a reload the ones still running and their progress are read over the debugger, and
//! the reloaded background is handed them again, its progress kept from going backwards.

use serde_json::Value;

use crate::error::Result;

/// Keeps every `onMessage` listener and records the messages that start a job. It only reaches
/// listeners added after it, so it runs before the background's script wherever it can.
const CAPTURE: &str = r"(types => {
  if (globalThis.__devJobs) return;
  const jobs = globalThis.__devJobs = { listeners: new Set(), requests: new Map() };
  const record = (message, sender) => {
    if (types.includes(message?.type)) {
      jobs.requests.set(JSON.stringify([message.type, message.data]), { message, sender });
      jobs.onRecord?.();
    }
  };
  jobs.record = record;
  record.isDevServerOwn = true;
  const events = new Set([globalThis.chrome?.runtime?.onMessage, globalThis.browser?.runtime?.onMessage]);
  for (const event of events) {
    if (!event) continue;
    const add = event.addListener.bind(event);
    const remove = event.removeListener.bind(event);
    add(record);
    event.addListener = (listener, ...rest) => {
      jobs.listeners.add(listener);
      add(listener, ...rest);
    };
    event.removeListener = listener => {
      jobs.listeners.delete(listener);
      remove(listener);
    };
  }
})";

/// Reads the requests whose job still runs, and the stored progress.
const SAVE: &str = r"(async (isRunning, fields) => {
  const requests = [];
  const running = new Map();
  for (const request of globalThis.__devJobs?.requests.values() ?? []) {
    const job = await isRunning(request.message, request.sender);
    if (!job) continue;
    const id = job === true ? JSON.stringify(request.message.data) : String(job);
    // A job asked for again keeps its latest request, and the tab any of them came from
    const sender = request.sender.tab ? request.sender : running.get(id)?.sender ?? request.sender;
    running.set(id, { message: request.message, sender });
  }
  const keys = fields.map(({ key }) => key);
  const storage = (globalThis.browser ?? globalThis.chrome)?.storage?.local;
  const progress = keys.length ? await storage.get(keys) : {};
  return { requests: [...running.values()], progress };
})";

/// Writes the saved progress back, holds each saved number until the job passes it again, and
/// hands the reloaded background the requests; answers how many were handed over.
const RESTORE: &str = r#"(async ({ requests, progress }, fields) => {
  if (!requests.length) return 0;
  const pause = () => new Promise(resolve => setTimeout(resolve, 100));
  for (let attempt = 0; attempt < 100 && !globalThis.__devJobs?.listeners.size; attempt++) await pause();
  const jobs = globalThis.__devJobs;
  if (!jobs?.listeners.size) throw new Error("the background listens to no message");
  await pause();
  // Firefox's Manifest V2 answers with promises under `browser` alone
  const storage = (globalThis.browser ?? globalThis.chrome)?.storage?.local;
  const floors = [];
  for (const { key, field } of fields) {
    const saved = progress[key];
    if (!saved) continue;
    const stored = (await storage.get(key))[key] ?? {};
    for (const [id, entry] of Object.entries(saved)) {
      if (typeof entry?.[field] !== "number") continue;
      stored[id] = entry;
      floors.push({ key, field, id, value: entry[field] });
    }
    await storage.set({ [key]: stored });
  }
  storage?.onChanged.addListener(changes => {
    for (const { key, field, id, value } of [...floors]) {
      const entries = changes[key]?.newValue;
      const current = entries?.[id]?.[field];
      if (typeof current !== "number" || current === value) continue;
      const floor = floors.findIndex(held => held.key === key && held.id === id && held.field === field);
      if (current > value) {
        floors.splice(floor, 1);
        continue;
      }
      entries[id][field] = value;
      storage.set({ [key]: entries });
    }
  });
  for (const { message, sender } of requests) {
    jobs.record(message, sender);
    for (const listener of jobs.listeners) listener(message, sender, () => {});
  }
  return requests.length;
})"#;

/// Reports what [`SAVE`] reads whenever a job is asked for or its progress moves, for a reload
/// nobody announces.
const REPORT: &str = r#"((read, fields) => {
  const jobs = globalThis.__devJobs;
  const report = globalThis.__BINDING__;
  if (!jobs || jobs.onRecord || !report) return;
  const send = async () => report(JSON.stringify({ kind: "jobs", saved: await read() }));
  // After the listeners that start the job have run
  jobs.onRecord = () => setTimeout(send);
  const keys = new Set(fields.map(({ key }) => key));
  const moved = changes => {
    if (Object.keys(changes).some(key => keys.has(key))) send();
  };
  moved.isDevServerOwn = true;
  globalThis.chrome?.storage?.local?.onChanged.addListener(moved);
})"#;

/// A stored number that must not go backwards: `field` of every entry of the object stored in
/// `storage.local` under `key`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProgressField {
    /// The storage key.
    pub key: String,
    /// The numeric field of each of its entries.
    pub field: String,
}

/// Which jobs are started again after an extension reload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestartSettings {
    /// The `type` of each runtime message that starts a job; none turns this off.
    pub requests: Vec<String>,
    /// A function of a recorded message and its sender answering nothing once its job ended, else
    /// the job it names (or `true`, one job per distinct data); a job restarts once.
    pub running: String,
    /// The progress kept across the reload.
    pub progress: Vec<ProgressField>,
}

impl RestartSettings {
    /// No job is started again.
    pub const OFF: Self = Self {
        requests: Vec::new(),
        running: String::new(),
        progress: Vec::new(),
    };

    /// Whether any job is started again.
    pub fn is_enabled(&self) -> bool {
        !self.requests.is_empty() && !self.running.is_empty()
    }

    /// Records the messages starting jobs in the background it is evaluated in.
    pub fn capture(&self) -> Result<String> {
        let requests = serde_json::to_string(&self.requests)?;
        Ok(format!("{CAPTURE}({requests});"))
    }

    /// One expression that resolves, in the background, to what [`Self::restore`] takes.
    pub fn save(&self) -> Result<String> {
        let requests = serde_json::to_string(&self.requests)?;
        let fields = serde_json::to_string(&self.progress)?;
        Ok(format!(
            "({CAPTURE}({requests}), {SAVE}(({}), {fields}))",
            self.running
        ))
    }

    /// Has the background it is evaluated in hand `binding` its running jobs as they change.
    pub fn report(&self, binding: &str) -> Result<String> {
        let fields = serde_json::to_string(&self.progress)?;
        let report = REPORT.replace("__BINDING__", binding);
        Ok(format!("{report}(() => {}, {fields});", self.save()?))
    }

    /// Starts the `saved` jobs again in the reloaded background, resolving to their number.
    pub fn restore(&self, saved: &Value) -> Result<String> {
        let fields = serde_json::to_string(&self.progress)?;
        Ok(format!("{RESTORE}({saved}, {fields})"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::continuity::resume::restart::{ProgressField, RestartSettings};
    use crate::error::Result;

    #[test]
    fn jobs_restart_only_when_a_request_and_its_check_are_named() {
        let mut settings = RestartSettings {
            requests: vec!["start".to_owned()],
            ..RestartSettings::default()
        };
        assert!(!settings.is_enabled());
        "() => true".clone_into(&mut settings.running);
        assert!(settings.is_enabled());
    }

    #[test]
    fn the_expressions_carry_the_settings() -> Result<()> {
        let settings = RestartSettings {
            requests: vec!["start".to_owned()],
            running: "isRunning".to_owned(),
            progress: vec![ProgressField {
                key: "jobs".to_owned(),
                field: "done".to_owned(),
            }],
        };
        let fields = r#"[{"key":"jobs","field":"done"}]"#;
        assert!(settings.capture()?.ends_with(r#"(["start"]);"#));
        assert!(settings
            .save()?
            .ends_with(&format!("((isRunning), {fields}))")));
        let saved = json!({ "requests": [] });
        assert!(settings
            .restore(&saved)?
            .ends_with(&format!(r#"({{"requests":[]}}, {fields})"#)));
        Ok(())
    }
}
