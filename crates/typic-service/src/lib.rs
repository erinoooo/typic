//! The Typic agent service.
//!
//! * [`service`] owns sessions and turns and is independent of the transport.
//! * [`server`] exposes the service over a Unix domain socket using `typic-protocol`.
//! * [`persistence`] stores sessions as JSON Lines files.
//! * [`config`] builds everything from a TOML file.

pub mod approvals;
pub mod audit;
pub mod config;
pub mod convert;
pub mod hooks;
pub mod jobs;
pub mod lsp;
pub mod persistence;
mod private;
pub mod project;
pub mod server;
pub mod service;
pub mod undo;

pub use config::Config;
pub use service::{ProviderEntry, Service, ServiceOptions};
