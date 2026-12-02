//! The hot compiler: one long-lived Bun process, started from the project root so it compiles with
//! the project's own `svelte/compiler`, that bundles a hot page with Svelte HMR and recompiles its
//! changed components. Its program lives in Rust ([`program::PROGRAM`]) and is handed to `bun -e`,
//! so neither repository keeps a script file for it.

mod program;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::watch;

use crate::changes::env_files;
use crate::driver::net::within;
use crate::error::{Error, Result};

const BUN: &str = "bun";
const EVALUATE_FLAG: &str = "-e";
/// Bun would otherwise load dotenv files into the compiler once, and those stale values would win
/// over every later edit.
const NO_ENV_FILE_FLAG: &str = "--no-env-file";
/// A first bundle reads the whole module graph; later ones are warm.
const REPLY_TIMEOUT: Duration = Duration::from_secs(60);

/// The scripts served in place of a hot page's built entry script, by their path in the build, as
/// base64 for `Fetch.fulfillRequest`.
pub type HotScripts = BTreeMap<String, Arc<str>>;

/// The latest hot scripts, or nothing until the first bundles are made.
pub type ServedScripts = watch::Receiver<Option<Arc<HotScripts>>>;

/// One hot page's bundle.
#[derive(Debug, Deserialize)]
pub(super) struct Bundle {
    /// The ES module, base64.
    pub(super) body: String,
    /// The Svelte modules it compiled, relative to the project root.
    pub(super) modules: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Updates {
    expressions: Vec<String>,
}

#[derive(Deserialize)]
struct Reply {
    id: u64,
    ok: Option<Value>,
    error: Option<String>,
}

/// The running Bun process and its pipes.
pub(super) struct HotCompiler {
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next_id: u64,
}

impl HotCompiler {
    /// Starts the compiler in `project_root`; it stops when dropped.
    pub(super) fn spawn(project_root: &Path) -> Result<Self> {
        let mut child = Command::new(BUN)
            .args([NO_ENV_FILE_FLAG, EVALUATE_FLAG, program::PROGRAM])
            .current_dir(project_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let missing = || Error::HotCompile("the compiler's pipes did not open".to_owned());
        let stdin = child.stdin.take().ok_or_else(missing)?;
        let stdout = child.stdout.take().ok_or_else(missing)?;
        Ok(Self {
            _child: child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            next_id: 1,
        })
    }

    async fn reply_to(&mut self, id: u64) -> Result<Value> {
        while let Some(line) = self.lines.next_line().await? {
            let Ok(reply) = serde_json::from_str::<Reply>(&line) else {
                tracing::debug!("hot compiler: {line}");
                continue;
            };
            let is_answer = reply.id == id;
            if !is_answer {
                continue;
            }
            if let Some(error) = reply.error {
                return Err(Error::HotCompile(error));
            }
            return Ok(reply.ok.unwrap_or(Value::Null));
        }
        Err(Error::HotCompile("the compiler stopped".to_owned()))
    }

    async fn request<T: DeserializeOwned>(&mut self, kind: &str, mut request: Value) -> Result<T> {
        let id = self.next_id;
        self.next_id += 1;
        if let Value::Object(fields) = &mut request {
            fields.insert("id".to_owned(), json!(id));
            fields.insert("kind".to_owned(), json!(kind));
        }
        let mut line = request.to_string();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        let reply = within(REPLY_TIMEOUT, "the hot compiler", self.reply_to(id)).await?;
        Ok(serde_json::from_value(reply)?)
    }

    /// The page whose module script is `entry`, bundled with Svelte HMR.
    pub(super) async fn bundle(
        &mut self,
        entry: &Path,
        browser: &str,
        manifest_version: Option<&Value>,
    ) -> Result<Bundle> {
        let request = json!({
            "entry": entry,
            "browser": browser,
            "manifestVersion": manifest_version,
            "envFiles": env_files(browser),
        });
        self.request("bundle", request).await
    }

    /// One expression per changed component (paths relative to the project root), each swapping
    /// it into a page that runs its bundle.
    pub(super) async fn update(&mut self, files: &[&str]) -> Result<Vec<String>> {
        let updates: Updates = self.request("update", json!({ "files": files })).await?;
        Ok(updates.expressions)
    }
}
