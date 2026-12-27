//! Protection / keepalive subsystems.
//!
//! `survival` implements the multi-resource survival guard (CPU/memory/I/O
//! pressure -> protect critical cgroups, cap heavy cgroups, journal + restore).

pub mod survival;

pub use survival::{
    OffenderSpec, ProtectedLimitSpec, ProtectionSpec, SurvivalActuator, SurvivalPolicy,
    SurvivalState, SurvivalStep, online_cores,
};
