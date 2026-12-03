//! What asks the dev server to stop: Ctrl+C, and the terminal's other ways of ending it (Ctrl+Break
//! or closing the console on Windows, a hang-up or termination elsewhere), so it can take out what
//! it put in the browser first.

/// Waits until the dev server is asked to stop; never returns when no signal can be listened to.
pub(super) async fn stop_requested() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        () = ctrl_c => {}
        () = other_signals() => {}
    }
}

#[cfg(windows)]
async fn other_signals() {
    use tokio::signal::windows::{ctrl_break, ctrl_close};
    let (Ok(mut breaks), Ok(mut closes)) = (ctrl_break(), ctrl_close()) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = breaks.recv() => {}
        _ = closes.recv() => {}
    }
}

#[cfg(unix)]
async fn other_signals() {
    use tokio::signal::unix::{signal, SignalKind};
    let (Ok(mut hangups), Ok(mut terminations)) = (
        signal(SignalKind::hangup()),
        signal(SignalKind::terminate()),
    ) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = hangups.recv() => {}
        _ = terminations.recv() => {}
    }
}
