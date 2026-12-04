//! Waits between the tries at something another process does in its own time.

use std::time::Duration;

/// The first wait of a [`Backoff`]: most waits end within a few of them.
const FIRST_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Waits between tries that start short and double up to a ceiling, so a quick answer is seen at
/// once and a slow one isn't asked too often.
#[derive(Debug)]
pub struct Backoff {
    delay: Duration,
    ceiling: Duration,
}

impl Backoff {
    /// Waits starting at 50 milliseconds and growing to `ceiling`.
    #[must_use]
    pub fn new(ceiling: Duration) -> Self {
        Self {
            delay: FIRST_RETRY_DELAY.min(ceiling),
            ceiling,
        }
    }

    /// Sleeps the current wait and doubles the next one.
    pub async fn wait(&mut self) {
        tokio::time::sleep(self.delay).await;
        self.delay = self.delay.saturating_mul(2).min(self.ceiling);
    }
}
