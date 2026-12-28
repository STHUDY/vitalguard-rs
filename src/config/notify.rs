//! `[notify]` desktop notification configuration for survival-guard limits.

use serde::{Deserialize, Serialize};

/// User notification settings.
///
/// Desktop notifications are delivered through `notify-send` running as the
/// target desktop user(s) via `runuser`, because the daemon itself runs as
/// root and must not write to a user's session bus directly.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotifyConfig {
    /// Master switch for notifications.
    pub enabled: bool,
    /// Enable desktop notifications (via `notify-send`).
    pub desktop: bool,
    /// Notify when the guard enters Active and applies limits.
    pub on_engage: bool,
    /// Notify when pressure clears and limits are restored.
    pub on_release: bool,
    /// Target username. Empty means notify all active user sessions that have
    /// a `/run/user/<uid>/bus` session bus.
    pub user: String,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            desktop: true,
            on_engage: true,
            on_release: true,
            user: String::new(),
        }
    }
}
