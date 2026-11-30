//! Chrome / Edge native messaging framing: every message is a 4-byte little-endian length
//! followed by that many bytes of UTF-8 JSON. The same framing is used on Kinora's own pipe
//! (`\\.\pipe\Kinora.Bridge`) between the native host and the running Kinora.
//!
//! Limits: the browser never sends more than 64 MiB; Kinora accepts at most [`MAX_IN`] (a
//! full-page screenshot is the largest message). Chrome refuses host → browser messages over
//! 1 MB, so [`write_message`] refuses anything larger than [`MAX_OUT`] before writing a byte.

use std::io::{self, Read, Write};

/// Largest message Kinora reads (browser → host, host → Kinora).
pub const MAX_IN: usize = 48 * 1024 * 1024;
/// Largest message Chrome accepts from a native host (1 MB).
pub const MAX_OUT: usize = 1024 * 1024;

/// Why a frame could not be read / written.
#[derive(Debug)]
pub enum FrameError {
    /// The stream ended cleanly before a new frame (the browser closed the port).
    Eof,
    /// Declared or actual length over the limit (`len`, `max`).
    TooLarge(usize, usize),
    /// Not valid UTF-8 / not JSON.
    BadJson(String),
    /// Transport error (includes a stream that ends inside a frame).
    Io(io::Error),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Eof => write!(f, "end of stream"),
            FrameError::TooLarge(n, max) => write!(f, "message of {n} bytes is over the {max} byte limit"),
            FrameError::BadJson(e) => write!(f, "invalid JSON: {e}"),
            FrameError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(e: io::Error) -> Self {
        FrameError::Io(e)
    }
}

/// Read one raw frame (at most `max` bytes of payload).
pub fn read_frame(r: &mut impl Read, max: usize) -> Result<Vec<u8>, FrameError> {
    let mut len = [0u8; 4];
    // A clean EOF before the first length byte ends the session; inside the header it is an error.
    let mut got = 0;
    while got < 4 {
        match r.read(&mut len[got..]) {
            Ok(0) if got == 0 => return Err(FrameError::Eof),
            Ok(0) => return Err(FrameError::Io(io::ErrorKind::UnexpectedEof.into())),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            // A closed pipe reads as "broken pipe" on Windows: the peer went away.
            Err(e) if got == 0 && e.kind() == io::ErrorKind::BrokenPipe => return Err(FrameError::Eof),
            Err(e) => return Err(e.into()),
        }
    }
    let n = u32::from_le_bytes(len) as usize;
    if n > max {
        return Err(FrameError::TooLarge(n, max));
    }
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

/// Read one frame and parse it as JSON.
pub fn read_message(r: &mut impl Read, max: usize) -> Result<serde_json::Value, FrameError> {
    let buf = read_frame(r, max)?;
    serde_json::from_slice(&buf).map_err(|e| FrameError::BadJson(e.to_string()))
}

/// Serialize `v` and write it as one frame of at most `max` bytes (nothing is written when it
/// is too large). Flushes.
pub fn write_message(w: &mut impl Write, v: &serde_json::Value, max: usize) -> Result<(), FrameError> {
    let body = serde_json::to_vec(v).map_err(|e| FrameError::BadJson(e.to_string()))?;
    write_frame(w, &body, max)
}

/// Write raw bytes as one frame (refused over `max`). Flushes.
pub fn write_frame(w: &mut impl Write, body: &[u8], max: usize) -> Result<(), FrameError> {
    if body.len() > max || body.len() > u32::MAX as usize {
        return Err(FrameError::TooLarge(body.len(), max));
    }
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    w.write_all(&out)?;
    w.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;

    #[test]
    fn roundtrip_and_layout() {
        let v = json!({"v": 1, "id": "a", "type": "ping", "text": "مرحبا"});
        let mut buf = Vec::new();
        write_message(&mut buf, &v, MAX_OUT).unwrap();
        let n = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
        assert_eq!(n, buf.len() - 4, "little-endian length prefix");
        assert_eq!(&buf[4..], serde_json::to_vec(&v).unwrap().as_slice());
        let mut c = Cursor::new(buf);
        assert_eq!(read_message(&mut c, MAX_IN).unwrap(), v);
        assert!(matches!(read_message(&mut c, MAX_IN), Err(FrameError::Eof)));
    }

    #[test]
    fn several_frames_in_one_stream() {
        let mut buf = Vec::new();
        for i in 0..3 {
            write_message(&mut buf, &json!({"i": i}), MAX_OUT).unwrap();
        }
        let mut c = Cursor::new(buf);
        for i in 0..3 {
            assert_eq!(read_message(&mut c, MAX_IN).unwrap()["i"], i);
        }
        assert!(matches!(read_frame(&mut c, MAX_IN), Err(FrameError::Eof)));
    }

    #[test]
    fn oversize_is_rejected() {
        // declared length over the limit: refused without reading the body
        let mut c = Cursor::new(vec![0xff, 0xff, 0xff, 0x7f]);
        assert!(matches!(read_frame(&mut c, MAX_IN), Err(FrameError::TooLarge(_, MAX_IN))));
        let mut c = Cursor::new([11u32.to_le_bytes().to_vec(), b"{\"a\":12345}".to_vec()].concat());
        assert!(matches!(read_frame(&mut c, 10), Err(FrameError::TooLarge(11, 10))));
        // host → browser over 1 MB: nothing written
        let big = json!({"text": "x".repeat(MAX_OUT)});
        let mut out = Vec::new();
        assert!(matches!(write_message(&mut out, &big, MAX_OUT), Err(FrameError::TooLarge(_, MAX_OUT))));
        assert!(out.is_empty());
        // exactly at the limit is fine
        let body = vec![b' '; MAX_OUT];
        write_frame(&mut out, &body, MAX_OUT).unwrap();
        assert_eq!(out.len(), MAX_OUT + 4);
    }

    #[test]
    fn truncated_and_bad_frames() {
        let mut c = Cursor::new(vec![5, 0]);
        assert!(matches!(read_frame(&mut c, MAX_IN), Err(FrameError::Io(_))));
        let mut c = Cursor::new([10u32.to_le_bytes().to_vec(), b"{\"a\"".to_vec()].concat());
        assert!(matches!(read_frame(&mut c, MAX_IN), Err(FrameError::Io(_))));
        let mut c = Cursor::new([3u32.to_le_bytes().to_vec(), b"{x}".to_vec()].concat());
        assert!(matches!(read_message(&mut c, MAX_IN), Err(FrameError::BadJson(_))));
        let mut c = Cursor::new([2u32.to_le_bytes().to_vec(), vec![0xc3, 0x28]].concat());
        assert!(matches!(read_message(&mut c, MAX_IN), Err(FrameError::BadJson(_))));
    }
}
