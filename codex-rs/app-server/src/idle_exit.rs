//! Ends the administrator daemon once nobody uses it, so elevated work and its MCP servers
//! never outlive the administrator's terminals. The standard daemon stays resident.

use std::time::Duration;

use tokio::time::Instant;

/// Long enough for a terminal to reconnect or for the next one to open.
pub(crate) const IDLE_EXIT_GRACE: Duration = Duration::from_secs(30);

pub(crate) struct IdleExit {
    enabled: bool,
    deadline: Option<Instant>,
}

impl IdleExit {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            deadline: None,
        }
    }

    /// Starts the grace period when the server becomes idle. Any use cancels it.
    pub(crate) fn observe(&mut self, idle: bool) {
        if self.enabled && idle {
            self.deadline
                .get_or_insert_with(|| Instant::now() + IDLE_EXIT_GRACE);
        } else {
            self.deadline = None;
        }
    }

    pub(crate) async fn expired(&self) {
        match self.deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    }
}

#[cfg(test)]
#[path = "idle_exit_tests.rs"]
mod tests;
