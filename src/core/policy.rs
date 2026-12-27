//! I/O QoS 策略状态机占位（M1 实现）；当前仅定义 `PolicyState`。

use std::fmt;

use serde::{Deserialize, Serialize};

/// Policy state machine states (see `docs/design.md` 4.1).
///
/// M0 only defines the state type; the full state machine and desired-state
/// calculation land in M1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PolicyState {
    #[default]
    Normal,
    Active,
    Releasing,
}

impl fmt::Display for PolicyState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Normal => f.write_str("normal"),
            Self::Active => f.write_str("active"),
            Self::Releasing => f.write_str("releasing"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_display_and_serde() {
        assert_eq!(PolicyState::default(), PolicyState::Normal);
        assert_eq!(PolicyState::Normal.to_string(), "normal");
        assert_eq!(PolicyState::Active.to_string(), "active");
        assert_eq!(PolicyState::Releasing.to_string(), "releasing");
        let json = serde_json::to_string(&PolicyState::Active).unwrap();
        assert_eq!(json, "\"active\"");
        let parsed: PolicyState = serde_json::from_str("\"releasing\"").unwrap();
        assert_eq!(parsed, PolicyState::Releasing);
    }
}
