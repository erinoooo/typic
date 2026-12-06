//! Line-delimited JSON framing shared by the service and clients.

use std::io::{self, BufRead, Read, Write};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::MAX_FRAME_BYTES;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    #[error("frame exceeds the {MAX_FRAME_BYTES}-byte limit")]
    TooLarge,
    #[error("invalid JSON in frame: {0}")]
    Json(#[from] serde_json::Error),
}

/// Reads one frame. Returns `Ok(None)` on a clean end-of-stream.
///
/// `scratch` is reused between calls so steady-state reads do not allocate.
/// Blank lines are skipped.
pub fn read_frame<T, R>(reader: &mut R, scratch: &mut Vec<u8>) -> Result<Option<T>, FrameError>
where
    T: DeserializeOwned,
    R: BufRead,
{
    loop {
        scratch.clear();
        let limit = (MAX_FRAME_BYTES + 1) as u64;
        let read = reader.by_ref().take(limit).read_until(b'\n', scratch)?;
        if read == 0 {
            return Ok(None);
        }
        if scratch.len() > MAX_FRAME_BYTES {
            return Err(FrameError::TooLarge);
        }
        let line = trim_newline(scratch);
        if line.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        return Ok(Some(serde_json::from_slice(line)?));
    }
}

/// Writes one frame followed by a newline, then flushes.
pub fn write_frame<T, W>(writer: &mut W, frame: &T) -> Result<(), FrameError>
where
    T: Serialize,
    W: Write,
{
    serde_json::to_writer(&mut *writer, frame)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn trim_newline(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == b'\n' || bytes[end - 1] == b'\r') {
        end -= 1;
    }
    &bytes[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn round_trips_and_skips_blank_lines() {
        let mut wire = Vec::new();
        write_frame(&mut wire, &serde_json::json!({"a": 1})).unwrap();
        wire.extend_from_slice(b"\n\r\n");
        write_frame(&mut wire, &serde_json::json!({"b": 2})).unwrap();

        let mut reader = Cursor::new(wire);
        let mut scratch = Vec::new();
        let first: serde_json::Value = read_frame(&mut reader, &mut scratch).unwrap().unwrap();
        let second: serde_json::Value = read_frame(&mut reader, &mut scratch).unwrap().unwrap();
        let end: Option<serde_json::Value> = read_frame(&mut reader, &mut scratch).unwrap();
        assert_eq!(first, serde_json::json!({"a": 1}));
        assert_eq!(second, serde_json::json!({"b": 2}));
        assert!(end.is_none());
    }

    #[test]
    fn rejects_oversized_frames() {
        let big = vec![b'x'; MAX_FRAME_BYTES + 10];
        let mut reader = Cursor::new(big);
        let mut scratch = Vec::new();
        let result: Result<Option<serde_json::Value>, _> = read_frame(&mut reader, &mut scratch);
        assert!(matches!(result, Err(FrameError::TooLarge)));
    }
}
