//! `[resume] urls` on Firefox. The parent process holds each of the add-on's ranged downloads
//! (`suspend`), hands it to the dev server over RDP, and answers it from the server's copy with a
//! replaced response, which the add-on reads as the source's own.

use std::sync::Arc;
use std::time::Duration;

use base64::prelude::{Engine, BASE64_STANDARD};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::continuity::resume::{Cache, Ranged};
use crate::driver::rdp::browser::process_script::parent_console;
use crate::driver::rdp::wire::connection::Connection;
use crate::driver::rdp::{evaluate, field, text_at, EVALUATION_RESULT_TYPE};
use crate::error::{Error, Result};
use crate::types::Port;

/// How long the server waits for the next held request: as long as the browser runs.
const NEXT_REQUEST_WAIT: Duration = Duration::from_hours(24 * 365);

/// Installs the holder in the parent process, replacing an earlier one. A request the server never
/// answers goes on to the network by itself.
const HOLDER: &str = r#"(() => {
  const KEY = Symbol.for("ext-dev-server.carrier");
  const shared = Cu.getGlobalForObject(Services);
  shared[KEY]?.stop();
  const { setTimeout, clearTimeout } = ChromeUtils.importESModule("resource://gre/modules/Timer.sys.mjs");
  const RELEASE_AFTER_MS = 75000;
  const TOPIC = "http-on-modify-request";
  const patterns = __PATTERNS__.map(pattern => new RegExp("^" + pattern.replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*").replace(/\?/g, ".") + "$"));
  const queue = [];
  const held = new Map();
  let waiter = null;
  let lastId = 0;
  const hand = () => {
    if (!waiter || !queue.length) return;
    const resolve = waiter;
    waiter = null;
    resolve(JSON.stringify(queue.shift()));
  };
  const release = id => {
    const request = held.get(id);
    if (!request) return null;
    held.delete(id);
    clearTimeout(request.timer);
    return request.channel;
  };
  const pass = id => release(id)?.resume();
  const rangeOf = channel => {
    try {
      return channel.getRequestHeader("Range");
    } catch {
      return null;
    }
  };
  const observer = {
    observe(subject) {
      const channel = subject.QueryInterface(Ci.nsIHttpChannel);
      const principal = channel.loadInfo.loadingPrincipal;
      if (!principal?.addonPolicy?.temporarilyInstalled || channel.requestMethod !== "GET") return;
      const url = channel.URI.spec;
      const range = rangeOf(channel);
      if (!range || !patterns.some(pattern => pattern.test(url))) return;
      const headers = [];
      channel.visitRequestHeaders({
        visitHeader: (name, value) => {
          if (name.toLowerCase() !== "cookie") headers.push([name, value]);
        }
      });
      const id = ++lastId;
      channel.suspend();
      held.set(id, { channel, timer: setTimeout(() => pass(id), RELEASE_AFTER_MS) });
      queue.push({ id, url, range, headers, origin: principal.originNoSuffix });
      hand();
    }
  };
  Services.obs.addObserver(observer, TOPIC);
  shared[KEY] = {
    next: () => new Promise(resolve => {
      waiter = resolve;
      hand();
    }),
    pass,
    answer(id, headers, body) {
      const channel = release(id);
      if (!channel) return false;
      try {
        const response = Cc["@mozilla.org/network/replaced-http-response;1"].createInstance(Ci.nsIReplacedHttpResponse);
        response.responseStatus = 206;
        response.responseStatusText = "Partial Content";
        for (const [name, value] of headers) response.setResponseHeader(name, value, false);
        response.responseBody = atob(body);
        channel.QueryInterface(Ci.nsIHttpChannelInternal).setResponseOverride(response);
        return true;
      } finally {
        channel.resume();
      }
    },
    stop() {
      Services.obs.removeObserver(observer, TOPIC);
      for (const id of [...held.keys()]) pass(id);
    }
  };
  return true;
})()"#;

/// The installed holder, in the parent process.
const CARRIER: &str = r#"Cu.getGlobalForObject(Services)[Symbol.for("ext-dev-server.carrier")]"#;

/// One request the parent process holds.
#[derive(Debug, Deserialize)]
struct Held {
    id: u64,
    url: String,
    range: String,
    headers: Vec<(String, String)>,
    origin: String,
}

async fn evaluate_in_parent(port: Port, expression: &str) -> Result<()> {
    let mut connection = Connection::open(port).await?;
    let console = parent_console(&mut connection).await?;
    let reply = evaluate(&mut connection, &console, expression).await?;
    match field(&reply, "exceptionMessage") {
        Some(thrown) => Err(Error::Protocol(thrown.to_owned())),
        None => Ok(()),
    }
}

/// The next request held, however long it takes to come.
async fn next_held(connection: &mut Connection, console: &str) -> Result<Held> {
    let evaluation = json!({
        "to": console,
        "type": "evaluateJSAsync",
        "text": format!("{CARRIER}.next()"),
        "mapped": { "await": true },
    });
    let reply = connection.request(evaluation).await?;
    let result_id = text_at(&reply, "/resultID")?;
    let is_result = |packet: &Value| {
        field(packet, "type") == Some(EVALUATION_RESULT_TYPE)
            && field(packet, "resultID") == Some(result_id.as_str())
    };
    let deadline = Instant::now() + NEXT_REQUEST_WAIT;
    let result = connection.wait_until(deadline, is_result).await?;
    Ok(serde_json::from_str(&text_at(&result, "/result")?)?)
}

/// Answers one held request from the cache, or lets it go on to the network.
async fn answer(port: Port, cache: &Cache, held: Held) -> Result<()> {
    let ranged = Ranged {
        url: &held.url,
        range: &held.range,
        headers: &held.headers,
    };
    let Held { id, range, .. } = &held;
    let Some(answer) = cache.answer(ranged).await else {
        tracing::info!("resume: left {range} to the browser");
        return evaluate_in_parent(port, &format!("{CARRIER}.pass({id})")).await;
    };
    tracing::info!(
        "resume: served {range} of {} bytes, {} held before it was asked",
        answer.total,
        answer.held_before
    );
    let headers = serde_json::to_string(&answer.response_headers(&held.origin))?;
    let body = BASE64_STANDARD.encode(&answer.bytes);
    let expression = format!(r#"{CARRIER}.answer({id}, {headers}, "{body}")"#);
    evaluate_in_parent(port, &expression).await
}

/// Holds the add-on's downloads `cache` names, and answers them until the browser closes.
pub(in crate::driver::rdp) async fn start(port: Port, cache: Arc<Cache>) -> Result<()> {
    let patterns = serde_json::to_string(cache.url_patterns())?;
    evaluate_in_parent(port, &HOLDER.replace("__PATTERNS__", &patterns)).await?;
    let mut connection = Connection::open(port).await?;
    let console = parent_console(&mut connection).await?;
    tokio::spawn(async move {
        loop {
            let held = match next_held(&mut connection, &console).await {
                Ok(held) => held,
                Err(error) => {
                    tracing::debug!("resume: no more downloads are held: {error}");
                    return;
                }
            };
            let cache = Arc::clone(&cache);
            tokio::spawn(async move {
                if let Err(error) = answer(port, &cache, held).await {
                    tracing::debug!("resume: a held request was gone before its answer: {error}");
                }
            });
        }
    });
    Ok(())
}
