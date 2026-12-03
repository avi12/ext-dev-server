//! Relayed worlds a dev server made for another extension and left behind when it stopped
//! without taking them out (its process was killed, or it ran an older version). Such a world's
//! calls reach no one any more. It is retired only when that is certain: its server's process,
//! which it names, has ended, or it names none and no other dev server runs at all.

use std::path::Path;

use tokio::process::Command;
use tokio::sync::OnceCell;

use crate::driver::cdp::session::frames::{FrameWorlds, WorldKind};
use crate::driver::cdp::session::Session;
use crate::error::Result;

/// The process id of the dev server a relayed world names, or `"retired"` once one is retired.
const SERVER_OF: &str =
    "globalThis.__devRelayServer?.retired ? 'retired' : (globalThis.__devRelayServer?.pid ?? null)";
/// Takes the extension's APIs out of a world no dev server serves, and marks it so.
const RETIRE: &str = "delete globalThis.chrome; delete globalThis.browser; globalThis.__devRelayServer = { retired: true };";
const RETIRED: &str = "retired";

/// The process ids of the dev servers running on this machine other than this one.
async fn other_servers() -> Vec<u32> {
    let own = std::process::id();
    let name = std::env::current_exe()
        .ok()
        .and_then(|path| Path::new(&path).file_name()?.to_str().map(str::to_owned))
        .unwrap_or_default();
    let listing = if cfg!(windows) {
        let filter = format!("IMAGENAME eq {name}");
        Command::new("tasklist")
            .args(["/FI", &filter, "/FO", "CSV", "/NH"])
            .output()
            .await
    } else {
        Command::new("pgrep").args(["-x", &name]).output().await
    };
    let Ok(listing) = listing else {
        return Vec::new();
    };
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .filter_map(|line| {
            let pid = if cfg!(windows) {
                line.split(',').nth(1)?.trim_matches('"')
            } else {
                line.trim()
            };
            pid.parse::<u32>().ok()
        })
        .filter(|pid| *pid != own)
        .collect()
}

/// Whether the world the server `named` made was left behind, `others` being the dev servers
/// that run now.
fn is_left_behind(named: Option<u64>, others: &[u32]) -> bool {
    match named {
        Some(pid) => !others.iter().any(|other| u64::from(*other) == pid),
        None => others.is_empty(),
    }
}

/// Retires the relayed worlds of other extensions in `frames` that were left behind; returns how
/// many. `others` holds the running dev servers, listed the first time a pass needs them.
pub(super) async fn retire_left_behind(
    inspector: &mut Session,
    frames: &[FrameWorlds],
    others: &OnceCell<Vec<u32>>,
) -> Result<usize> {
    let mut retired = 0;
    for &context_id in frames.iter().flat_map(|frame| &frame.foreign_relays) {
        let named = inspector.value_of(SERVER_OF, context_id).await?;
        let is_retired = named.as_ref().and_then(serde_json::Value::as_str) == Some(RETIRED);
        if is_retired {
            continue;
        }
        let pid = named.as_ref().and_then(serde_json::Value::as_u64);
        let others = others.get_or_init(other_servers).await;
        if !is_left_behind(pid, others) {
            continue;
        }
        inspector
            .shut_down_world(context_id, &[], WorldKind::CutOff)
            .await?;
        inspector.run_in(context_id, RETIRE).await?;
        retired += 1;
    }
    Ok(retired)
}

#[cfg(test)]
mod tests {
    use crate::driver::cdp::supervisor::reconcile::foreign::is_left_behind;

    const RUNNING: u32 = 40;
    const ENDED: u64 = 41;

    #[test]
    fn only_a_world_no_running_server_serves_is_left_behind() {
        assert!(!is_left_behind(Some(u64::from(RUNNING)), &[RUNNING]));
        assert!(is_left_behind(Some(ENDED), &[RUNNING]));
        assert!(!is_left_behind(None, &[RUNNING]));
        assert!(is_left_behind(None, &[]));
    }
}
