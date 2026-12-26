//! Prompt construction and reply checks shared by the engine's callers.
//!
//! The caller supplies corpus material, world state and the front end in use.
//! This crate has no endpoint, event sink or turn lifecycle.

pub mod assemble;
pub mod guard;
pub mod leak;
pub mod persona;
pub mod text;

/// The front end the user is on. The host's usage guide covers only that one's operations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Frontend {
    #[default]
    App,
    Terminal,
}

impl Frontend {
    /// The word wording keys use for this front end (`harness.guide.<key>`).
    pub fn key(self) -> &'static str {
        match self {
            Frontend::App => "app",
            Frontend::Terminal => "terminal",
        }
    }
}
