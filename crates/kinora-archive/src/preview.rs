//! One entry into memory for the browser's preview (text, image) without extracting the rest.
//! Refused when it would be expensive: a big solid 7z / RAR or a big compressed tar must be
//! decoded from the start up to the entry.

use std::io::Read;
use std::path::Path;

use crate::format::{self, Format};
use crate::list::{self, norm};
use crate::names::NameEncoding;
use crate::{stream, Error};

/// Largest entry read for a preview.
pub const MAX_PREVIEW: u64 = 32 << 20;
/// Archives that must be decoded from the start are previewed only up to this size.
pub const MAX_STREAM_ARCHIVE: u64 = 256 << 20;

/// What the preview shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Plain text.
    Text,
    /// A picture.
    Image,
}

/// Preview kind by the entry's extension (`None` = no preview).
pub fn kind_of(name: &str) -> Option<Kind> {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    const TEXT: [&str; 30] = [
        "txt", "md", "log", "csv", "tsv", "json", "xml", "html", "htm", "css", "ini", "cfg", "conf", "toml", "yaml", "yml", "rs", "py", "js", "ts", "c", "h", "cpp", "hpp", "java", "cs", "bat", "ps1", "sh", "srt",
    ];
    const IMG: [&str; 7] = ["png", "jpg", "jpeg", "gif", "bmp", "webp", "ico"];
    if TEXT.contains(&ext.as_str()) || ext == "sql" || ext == "nfo" {
        Some(Kind::Text)
    } else if IMG.contains(&ext.as_str()) {
        Some(Kind::Image)
    } else {
        None
    }
}

/// Text of a preview: UTF-8 (BOM or not), UTF-16 with a BOM, else Windows-1256 when that reads
/// as Arabic, else Windows-1252. At most `max_chars` characters.
pub fn decode_text(b: &[u8], max_chars: usize) -> String {
    let s = if let Some(r) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(r).into_owned()
    } else if b.starts_with(&[0xFF, 0xFE]) {
        encoding_rs::UTF_16LE.decode(b).0.into_owned()
    } else if b.starts_with(&[0xFE, 0xFF]) {
        encoding_rs::UTF_16BE.decode(b).0.into_owned()
    } else if let Ok(s) = std::str::from_utf8(b) {
        s.to_owned()
    } else if crate::names::guess([b], crate::names::system_is_arabic()) == NameEncoding::Cp1256 {
        crate::names::cp1256(b)
    } else {
        encoding_rs::WINDOWS_1252.decode(b).0.into_owned()
    };
    s.chars().take(max_chars).collect()
}

/// Read the entry `entry` (a path as [`crate::list`] gives it) of `archive`, at most `max`
/// bytes (`Err(Unsupported)` when bigger or too costly to reach).
pub fn read_entry(archive: &Path, entry: &str, password: Option<&str>, enc: NameEncoding, max: u64) -> Result<Vec<u8>, Error> {
    let archive = format::first_volume(archive);
    let fmt = format::detect(&archive).ok_or(Error::NotArchive)?;
    let size = std::fs::metadata(&archive)?.len();
    let pw = password.filter(|p| !p.is_empty());
    let too_big = || Error::Unsupported("too large to preview".into());
    match fmt {
        Format::Zip => {
            let mut z = list::open_zip(&archive)?;
            let legacy = list::zip_encoding(&z, enc);
            let idx = (0..z.len())
                .find(|&i| z.by_index_data(i).map(|e| norm(&crate::names::decode(e.name_raw(), false, legacy)) == entry).unwrap_or(false))
                .ok_or_else(|| Error::Corrupt(format!("{entry}: not found")))?;
            let (enc_, sz) = {
                let e = z.by_index_data(idx).map_err(list::zip_err)?;
                (e.encrypted(), e.size())
            };
            if sz > max {
                return Err(too_big());
            }
            let mut f = if enc_ {
                z.by_index_decrypt(idx, pw.ok_or(Error::PasswordNeeded)?.as_bytes()).map_err(list::zip_err)?
            } else {
                z.by_index(idx).map_err(list::zip_err)?
            };
            let r = stream::read_capped(&mut f, max);
            r.map_err(|e| if enc_ { Error::WrongPassword } else { Error::Corrupt(e.to_string()) })
        }
        Format::SevenZ => {
            let have = pw.is_some();
            let mut r = sevenz_rust2::ArchiveReader::open(&archive, list::sz_password(pw)).map_err(|e| list::sz_err(e, have))?;
            r.set_thread_count(1);
            if r.archive().is_solid && size > MAX_STREAM_ARCHIVE {
                return Err(too_big());
            }
            let mut out: Option<Result<Vec<u8>, Error>> = None;
            let res = r.for_each_entries_with_decision(|e, data| {
                if norm(&e.name) != entry {
                    return Ok(sevenz_rust2::EntryDecision::Continue);
                }
                out = Some(if e.size > max { Err(too_big()) } else { stream::read_capped(data, max).map_err(|_| if have { Error::WrongPassword } else { Error::Corrupt(entry.to_owned()) }) });
                Ok(sevenz_rust2::EntryDecision::Stop)
            });
            match out {
                Some(r) => r,
                None => Err(res.err().map(|e| list::sz_err(e, have)).unwrap_or_else(|| Error::Corrupt(format!("{entry}: not found")))),
            }
        }
        #[cfg(not(feature = "rar"))]
        Format::Rar => Err(Error::Unsupported("RAR (this build has no UnRAR)".into())),
        #[cfg(feature = "rar")]
        Format::Rar => {
            let have = pw.is_some();
            let arc = match pw {
                Some(p) => unrar::Archive::with_password(&archive, p.as_bytes()),
                None => unrar::Archive::new(&archive),
            };
            let mut open = arc.open_for_processing().map_err(|e| list::rar_err(e, have))?;
            if open.is_solid() && size > MAX_STREAM_ARCHIVE {
                return Err(too_big());
            }
            while let Some(h) = open.read_header().map_err(|e| list::rar_err(e, have))? {
                if norm(&h.entry().filename.to_string_lossy()) == entry && h.entry().is_file() {
                    if h.entry().unpacked_size > max {
                        return Err(too_big());
                    }
                    return h.read().map(|(v, _)| v).map_err(|e| list::rar_err(e, have));
                }
                open = h.skip().map_err(|e| list::rar_err(e, have))?;
            }
            Err(Error::Corrupt(format!("{entry}: not found")))
        }
        f if f.is_tar() => {
            if f != Format::Tar && size > MAX_STREAM_ARCHIVE {
                return Err(too_big());
            }
            let r = stream::open_stream(&archive, f.stream().unwrap_or(format::Stream::None))?;
            let mut a = tar::Archive::new(r);
            for e in a.entries().map_err(|e| Error::Corrupt(e.to_string()))? {
                let mut e = e.map_err(|e| Error::Corrupt(e.to_string()))?;
                if norm(&list::tar_name(&e.path_bytes())) == entry {
                    if e.size() > max {
                        return Err(too_big());
                    }
                    return stream::read_capped(&mut e, max).map_err(|e| Error::Corrupt(e.to_string()));
                }
            }
            Err(Error::Corrupt(format!("{entry}: not found")))
        }
        f => {
            let mut r = stream::open_stream(&archive, f.stream().unwrap_or(format::Stream::None))?;
            let mut v = Vec::new();
            (&mut r).take(max + 1).read_to_end(&mut v).map_err(|e| Error::Corrupt(e.to_string()))?;
            if v.len() as u64 > max {
                return Err(too_big());
            }
            Ok(v)
        }
    }
}
