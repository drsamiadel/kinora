//! Decompression streams for tar / single-file formats, and byte-counting readers / writers
//! used for progress, cancel and the zip-bomb budget.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use crate::format::Stream;

/// A reader over the decompressed bytes of `path`.
pub fn open_stream(path: &Path, s: Stream) -> std::io::Result<Box<dyn Read + Send>> {
    let f = BufReader::with_capacity(256 * 1024, File::open(path)?);
    Ok(wrap(f, s)?)
}

/// Wrap `r` (compressed bytes) in the decoder for `s`.
pub fn wrap<R: Read + Send + 'static>(r: R, s: Stream) -> std::io::Result<Box<dyn Read + Send>> {
    Ok(match s {
        Stream::None => Box::new(r),
        Stream::Gz => Box::new(flate2::read::MultiGzDecoder::new(r)),
        Stream::Xz => Box::new(lzma_rust2::XzReader::new(r, true)),
        Stream::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        Stream::Zst => Box::new(zstd::Decoder::new(r)?),
    })
}

/// Original file name stored in a gzip header (may be absent; not trusted as a path).
pub fn gzip_name(path: &Path) -> Option<String> {
    let f = BufReader::new(File::open(path).ok()?);
    let d = flate2::read::GzDecoder::new(f);
    let raw = d.header()?.filename()?;
    let s = match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        Err(_) => encoding_rs::WINDOWS_1252.decode(raw).0.into_owned(),
    };
    let s = s.trim().to_owned();
    (!s.is_empty()).then_some(s)
}

/// Uncompressed size from a gzip trailer (ISIZE, modulo 4 GiB): only meaningful for a single
/// member smaller than 4 GiB, so `None` for files of 4 GiB or more.
pub fn gzip_isize(path: &Path) -> Option<u64> {
    use std::io::{Seek, SeekFrom};
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if !(18..u32::MAX as u64).contains(&len) {
        return None;
    }
    f.seek(SeekFrom::End(-4)).ok()?;
    let mut b = [0u8; 4];
    f.read_exact(&mut b).ok()?;
    Some(u32::from_le_bytes(b) as u64)
}

/// Copy `r` to `w` in chunks, calling `tick(n)` after each chunk; `tick` returns an error to
/// stop (cancel, budget exceeded).
pub fn copy_with(r: &mut dyn Read, w: &mut dyn std::io::Write, tick: &mut dyn FnMut(u64) -> std::io::Result<()>) -> std::io::Result<u64> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        w.write_all(&buf[..n])?;
        total += n as u64;
        tick(n as u64)?;
    }
    Ok(total)
}

/// Read at most `max` bytes; `Err` when there is more.
pub fn read_capped(r: &mut dyn Read, max: u64) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    r.take(max + 1).read_to_end(&mut out)?;
    if out.len() as u64 > max {
        return Err(std::io::Error::other("too large"));
    }
    Ok(out)
}
