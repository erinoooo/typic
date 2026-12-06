//! Undo records for file changes.
//!
//! Before a file tool replaces a file, it hands the file's previous state to an [`UndoLog`],
//! so the change can be taken back later. The log itself is provided by the host, which decides
//! where the records are kept.

use std::io;
use std::path::Path;

pub trait UndoLog: Send + Sync + std::fmt::Debug {
    /// Keeps the previous state of `path` before it changes. `previous` is `None` when the file
    /// is new. An error means the change must not be made, since it could not be undone.
    fn record(&self, path: &Path, previous: Option<&[u8]>) -> io::Result<()>;
}
