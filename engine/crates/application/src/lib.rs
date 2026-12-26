//! Command handlers and the lifetime of one open home, save and corpus.
//! Callers supply model, network and credential services through api::port.

pub mod clock;
pub mod corpus;
mod display;
pub mod engine;
pub mod params;
pub mod tracking;

pub use engine::{Engine, Ports};
pub use world::settings::BIO_MAX;

/// Run the same synthetic visibility checks as the storage test suite.
pub mod leakcheck {
    pub use world::leakcheck::{leaks, run};
}

pub use save_store::{home, update};
use save_store::{lock, relocate, saves};
