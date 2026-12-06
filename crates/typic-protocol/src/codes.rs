//! Stable error codes carried in `ErrorBody::code`.
//!
//! Codes are strings so that new codes can be added without a protocol bump;
//! clients should treat unknown codes as generic failures.

/// The request was malformed or its parameters were rejected.
pub const INVALID_REQUEST: &str = "invalid_request";
/// The first frame on a connection was not `hello`.
pub const HANDSHAKE_REQUIRED: &str = "handshake_required";
/// The client speaks a protocol version the service does not support.
pub const VERSION_MISMATCH: &str = "version_mismatch";
/// The referenced session or permission request does not exist.
pub const NOT_FOUND: &str = "not_found";
/// The session already has a turn in progress, or cannot be used right now.
pub const BUSY: &str = "busy";
/// The service is already running its maximum number of concurrent turns.
pub const TOO_MANY_TURNS: &str = "too_many_turns";
/// The requested provider is not configured.
pub const UNKNOWN_PROVIDER: &str = "unknown_provider";
/// A session with the same id already exists.
pub const ALREADY_EXISTS: &str = "already_exists";
/// The chat reached its configured cost cap.
pub const BUDGET_EXCEEDED: &str = "budget_exceeded";
/// Unexpected internal failure; the service logged the details.
pub const INTERNAL: &str = "internal";
