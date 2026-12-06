//! Public wire protocol for the Typic service.
//!
//! The transport is a stream of UTF-8 JSON objects, one per line (JSON Lines),
//! carried over a local Unix domain socket. The types in this crate are the
//! *wire* representation: they are deliberately decoupled from the runtime's
//! internal Rust types so the runtime can change without breaking clients.
//!
//! The authoritative description of the protocol lives in `docs/protocol.md`.

pub mod codes;
pub mod framing;
pub mod paths;
pub mod wire;

/// A JSON Schema for the protocol's client and server frames.
pub fn schema() -> serde_json::Value {
    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Typic protocol v1",
        "client": schemars::schema_for!(wire::ClientFrame),
        "server": schemars::schema_for!(wire::ServerFrame),
    })
}

#[cfg(unix)]
pub mod client;

pub use wire::*;

/// The protocol version this crate speaks. Bumped on any incompatible change.
pub const PROTOCOL_VERSION: u32 = 1;

/// Largest accepted frame, in bytes, including the trailing newline.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
