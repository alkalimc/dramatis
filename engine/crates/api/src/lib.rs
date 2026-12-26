//! The seam between the engine and the UI.
//!
//! The UI and the engine share one process; the UI reaches the engine only through the
//! commands in [`commands`] and hears from it only through [`events`]. Those types exist
//! once, here: the TypeScript side (`frontend/ui/src/api/gen.ts`) is generated from them, and CI
//! fails if the committed file differs from a fresh export.
//!
//! No user-visible sentence is composed on this side. Errors are codes, activities and
//! tool actions are typed; the UI turns them into words through i18n keys and the
//! corpus's wording.
//!
//! Also here, because both the app and the offline tools read them: the tool schemas the
//! model sees ([`tools`]) and the endpoints file ([`endpoints`]).

/// Application identity shared by front ends and prompt fingerprints.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");

pub mod cites;
pub mod commands;
pub mod endpoints;
pub mod error;
pub mod events;
pub mod port;
pub mod tools;
pub mod types;
pub mod views;

pub use commands::{Api, COMMANDS, Stub};
pub use error::{ApiError, ApiResult};
pub use events::EVENTS;
