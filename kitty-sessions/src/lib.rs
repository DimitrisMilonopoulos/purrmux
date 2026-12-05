//! kitty remote control, agent detection and session files.
//!
//! The library the purrmux helpers (and the Rust shell) share. The Python in
//! `session-management/` is the behavioural spec; see PLAN.md.

pub mod actions;
pub mod agents;
pub mod colors;
pub mod fzf;
pub mod git;
pub mod log;
pub mod py;
pub mod pyjson;
pub mod rc;
pub mod roster;
pub mod sessions;

pub use agents::{Agent, collect_agents, group_by_session, status_counts};
pub use rc::Kitty;
