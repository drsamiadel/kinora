//! "Download all" as a zip **streamed** while it is sent: no temporary file, no compression
//! (photos and videos do not shrink), CRC computed on the fly and written in data descriptors.
//! Because every size is known up front, the exact archive length is computed first
//! ([`Plan::total`]), so the phone shows real progress. ZIP64 records are used per entry /
//! for the directory only when a size or offset needs them. Names are UTF-8 (flag bit 11).

use std::io::{self, Read, Write};

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const DESC_SIG: u32 = 0x0807_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const EOCD64_SIG: u32 = 0x0606_4b50;
const LOC64_SIG: u32 = 0x0706_4b50;
/// General purpose flags: data descriptor (bit 3) + UTF-8 names (bit 11).
const FLAGS: u16 = 0x0808;
const LIMIT32: u64 = 0xFFFF_FFFF;

/// One file to put in the archive.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Name inside the archive.
    pub name: String,
    /// Size in bytes (exactly this many bytes are written).
    pub size: u64,
    /// Modification time, seconds since 1970 (UTC).
    pub mtime: u64,
}

#[derive(Clone, Debug)]
struct Planned {
    name: Vec<u8>,
    size: u64,
    time: u16,
    date: u16,
    offset: u64,
    /// Local header + descriptor in ZIP64 form (size too big).
    big: bool,
}

/// Layout of an archive, computed before writing.
#[derive(Clone, Debug)]
pub struct Plan {
    entries: Vec<Planned>,
    cd_offset: u64,
    cd_size: u64,
    zip64_end: bool,
    total: u64,
}

/// DOS `(time, date)` of a Unix time (UTC; 1980-01-01 at the earliest).
pub fn dos_time(unix: u64) -> (u16, u16) {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    if y < 1980 {
        return (0, (1 << 5) | 1);
    }
    let y = y.min(2107);
    let (h, mi, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    let time = ((h << 11) | (mi << 5) | (s / 2)) as u16;
    let date = (((y - 1980) as u16) << 9) | ((m as u16) << 5) | d as u16;
    (time, date)
}

/// Make names unique inside the archive (`a.jpg`, `a (2).jpg`, …), comparing case-insensitively.
pub fn unique_names(names: &[String]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    names
        .iter()
        .map(|n| {
            let mut cand = n.clone();
            let mut i = 2;
            while seen.iter().any(|s| s.eq_ignore_ascii_case(&cand)) {
                cand = match n.rsplit_once('.') {
                    Some((a, b)) if !a.is_empty() => format!("{a} ({i}).{b}"),
                    _ => format!("{n} ({i})"),
                };
                i += 1;
            }
            seen.push(cand.clone());
            cand
        })
        .collect()
}

impl Plan {
    /// Plan an archive of `entries`.
    pub fn new(entries: &[Entry]) -> Plan {
        Plan::with_limit(entries, LIMIT32)
    }

    /// As [`Plan::new`] with a custom 32-bit limit (tests force ZIP64 with a small one).
    pub fn with_limit(entries: &[Entry], limit: u64) -> Plan {
        let mut off = 0u64;
        let mut planned = Vec::with_capacity(entries.len());
        for e in entries {
            let (time, date) = dos_time(e.mtime);
            let name = e.name.as_bytes().to_vec();
            let big = e.size >= limit;
            let local = 30 + name.len() as u64 + if big { 20 } else { 0 };
            let desc = if big { 24 } else { 16 };
            planned.push(Planned { name, size: e.size, time, date, offset: off, big });
            off += local + e.size + desc;
        }
        let cd_offset = off;
        let cd_size: u64 = planned.iter().map(|p| 46 + p.name.len() as u64 + central_extra_len(p, limit)).sum();
        let zip64_end = cd_offset >= limit || cd_size >= limit || planned.len() >= 0xFFFF;
        let total = cd_offset + cd_size + if zip64_end { 56 + 20 } else { 0 } + 22;
        Plan { entries: planned, cd_offset, cd_size, zip64_end, total }
    }

    /// Exact archive length in bytes.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Write the archive. `open(i)` gives the content of entry `i`; exactly the planned size is
    /// written (a file that shrank is padded with zeros, one that grew is cut), so the length
    /// always matches [`Plan::total`]. Returns the bytes written.
    pub fn write<W: Write>(&self, w: &mut W, mut open: impl FnMut(usize) -> io::Result<Box<dyn Read>>) -> io::Result<u64> {
        self.write_limit(w, &mut open, LIMIT32)
    }

    fn write_limit<W: Write>(&self, w: &mut W, open: &mut dyn FnMut(usize) -> io::Result<Box<dyn Read>>, limit: u64) -> io::Result<u64> {
        let mut out = Counter { w, n: 0 };
        let mut crcs = Vec::with_capacity(self.entries.len());
        let mut buf = vec![0u8; 256 * 1024];
        for (i, p) in self.entries.iter().enumerate() {
            debug_assert_eq!(out.n, p.offset);
            // Local header (sizes and CRC in the descriptor).
            let mut h = Vec::with_capacity(64 + p.name.len());
            put32(&mut h, LOCAL_SIG);
            put16(&mut h, if p.big { 45 } else { 20 });
            put16(&mut h, FLAGS);
            put16(&mut h, 0); // stored
            put16(&mut h, p.time);
            put16(&mut h, p.date);
            put32(&mut h, 0);
            put32(&mut h, if p.big { 0xFFFF_FFFF } else { 0 });
            put32(&mut h, if p.big { 0xFFFF_FFFF } else { 0 });
            put16(&mut h, p.name.len() as u16);
            put16(&mut h, if p.big { 20 } else { 0 });
            h.extend_from_slice(&p.name);
            if p.big {
                put16(&mut h, 1);
                put16(&mut h, 16);
                put64(&mut h, 0);
                put64(&mut h, 0);
            }
            out.write_all(&h)?;
            // Data.
            let mut crc = crc32fast::Hasher::new();
            let mut left = p.size;
            let mut src = open(i).unwrap_or_else(|_| Box::new(io::empty()));
            while left > 0 {
                let want = left.min(buf.len() as u64) as usize;
                let n = match src.read(&mut buf[..want]) {
                    Ok(0) | Err(_) => {
                        // Shrunk / unreadable: pad with zeros.
                        buf[..want].fill(0);
                        want
                    }
                    Ok(n) => n,
                };
                crc.update(&buf[..n]);
                out.write_all(&buf[..n])?;
                left -= n as u64;
            }
            let crc = crc.finalize();
            crcs.push(crc);
            // Data descriptor.
            let mut d = Vec::with_capacity(24);
            put32(&mut d, DESC_SIG);
            put32(&mut d, crc);
            if p.big {
                put64(&mut d, p.size);
                put64(&mut d, p.size);
            } else {
                put32(&mut d, p.size as u32);
                put32(&mut d, p.size as u32);
            }
            out.write_all(&d)?;
        }
        // Central directory.
        debug_assert_eq!(out.n, self.cd_offset);
        for (p, crc) in self.entries.iter().zip(&crcs) {
            let size_big = p.size >= limit;
            let off_big = p.offset >= limit;
            let mut h = Vec::with_capacity(80 + p.name.len());
            put32(&mut h, CENTRAL_SIG);
            put16(&mut h, 45); // made by: MS-DOS, spec 4.5
            put16(&mut h, if size_big || off_big { 45 } else { 20 });
            put16(&mut h, FLAGS);
            put16(&mut h, 0);
            put16(&mut h, p.time);
            put16(&mut h, p.date);
            put32(&mut h, *crc);
            put32(&mut h, if size_big { 0xFFFF_FFFF } else { p.size as u32 });
            put32(&mut h, if size_big { 0xFFFF_FFFF } else { p.size as u32 });
            put16(&mut h, p.name.len() as u16);
            put16(&mut h, central_extra_len(p, limit) as u16);
            put16(&mut h, 0); // comment
            put16(&mut h, 0); // disk
            put16(&mut h, 0); // internal attributes
            put32(&mut h, 0); // external attributes
            put32(&mut h, if off_big { 0xFFFF_FFFF } else { p.offset as u32 });
            h.extend_from_slice(&p.name);
            if size_big || off_big {
                put16(&mut h, 1);
                put16(&mut h, (central_extra_len(p, limit) - 4) as u16);
                if size_big {
                    put64(&mut h, p.size);
                    put64(&mut h, p.size);
                }
                if off_big {
                    put64(&mut h, p.offset);
                }
            }
            out.write_all(&h)?;
        }
        let n = self.entries.len() as u64;
        if self.zip64_end {
            let eocd64_at = out.n;
            let mut e = Vec::with_capacity(76);
            put32(&mut e, EOCD64_SIG);
            put64(&mut e, 44);
            put16(&mut e, 45);
            put16(&mut e, 45);
            put32(&mut e, 0);
            put32(&mut e, 0);
            put64(&mut e, n);
            put64(&mut e, n);
            put64(&mut e, self.cd_size);
            put64(&mut e, self.cd_offset);
            put32(&mut e, LOC64_SIG);
            put32(&mut e, 0);
            put64(&mut e, eocd64_at);
            put32(&mut e, 1);
            out.write_all(&e)?;
        }
        let mut e = Vec::with_capacity(22);
        put32(&mut e, EOCD_SIG);
        put16(&mut e, 0);
        put16(&mut e, 0);
        let n16 = if self.zip64_end { 0xFFFF } else { n as u16 };
        put16(&mut e, n16);
        put16(&mut e, n16);
        put32(&mut e, if self.zip64_end { 0xFFFF_FFFF } else { self.cd_size as u32 });
        put32(&mut e, if self.zip64_end { 0xFFFF_FFFF } else { self.cd_offset as u32 });
        put16(&mut e, 0);
        out.write_all(&e)?;
        out.flush()?;
        Ok(out.n)
    }
}

fn central_extra_len(p: &Planned, limit: u64) -> u64 {
    let mut n = 0;
    if p.size >= limit {
        n += 16;
    }
    if p.offset >= limit {
        n += 8;
    }
    if n > 0 {
        n + 4
    } else {
        0
    }
}

fn put16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn put32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn put64(v: &mut Vec<u8>, x: u64) {
    v.extend_from_slice(&x.to_le_bytes());
}

struct Counter<'a, W: Write> {
    w: &'a mut W,
    n: u64,
}

impl<W: Write> Write for Counter<'_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.w.write(b)?;
        self.n += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16at(b: &[u8], i: usize) -> u16 {
        u16::from_le_bytes(b[i..i + 2].try_into().unwrap())
    }
    fn u32at(b: &[u8], i: usize) -> u32 {
        u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
    }
    fn u64at(b: &[u8], i: usize) -> u64 {
        u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
    }

    /// Independent reader: EOCD (→ ZIP64 EOCD) → central directory → local headers → data, CRC.
    fn read_zip(z: &[u8]) -> Vec<(String, Vec<u8>)> {
        let e = z.len() - 22;
        assert_eq!(u32at(z, e), EOCD_SIG);
        let (mut count, mut cd_size, mut cd_off) = (u16at(z, e + 10) as u64, u32at(z, e + 12) as u64, u32at(z, e + 16) as u64);
        if count == 0xFFFF {
            let loc = e - 20;
            assert_eq!(u32at(z, loc), LOC64_SIG);
            let e64 = u64at(z, loc + 8) as usize;
            assert_eq!(u32at(z, e64), EOCD64_SIG);
            count = u64at(z, e64 + 32);
            cd_size = u64at(z, e64 + 40);
            cd_off = u64at(z, e64 + 48);
        }
        let mut out = Vec::new();
        let mut i = cd_off as usize;
        for _ in 0..count {
            assert_eq!(u32at(z, i), CENTRAL_SIG);
            assert_eq!(u16at(z, i + 8) & 0x0800, 0x0800, "utf-8 flag");
            let crc = u32at(z, i + 16);
            let mut size = u32at(z, i + 24) as u64;
            let nlen = u16at(z, i + 28) as usize;
            let xlen = u16at(z, i + 30) as usize;
            let mut off = u32at(z, i + 42) as u64;
            let name = String::from_utf8(z[i + 46..i + 46 + nlen].to_vec()).unwrap();
            // ZIP64 extra
            let mut x = i + 46 + nlen;
            let xend = x + xlen;
            while x < xend {
                let (id, len) = (u16at(z, x), u16at(z, x + 2) as usize);
                if id == 1 {
                    let mut k = x + 4;
                    if size == 0xFFFF_FFFF {
                        size = u64at(z, k);
                        k += 16;
                    }
                    if off == 0xFFFF_FFFF {
                        off = u64at(z, k);
                    }
                }
                x += 4 + len;
            }
            let o = off as usize;
            assert_eq!(u32at(z, o), LOCAL_SIG);
            let ln = u16at(z, o + 26) as usize;
            let lx = u16at(z, o + 28) as usize;
            assert_eq!(&z[o + 30..o + 30 + ln], name.as_bytes());
            let data = z[o + 30 + ln + lx..o + 30 + ln + lx + size as usize].to_vec();
            assert_eq!(crc32fast::hash(&data), crc, "crc of {name}");
            let d = o + 30 + ln + lx + size as usize;
            assert_eq!(u32at(z, d), DESC_SIG);
            assert_eq!(u32at(z, d + 4), crc);
            out.push((name, data));
            i += 46 + nlen + xlen + u16at(z, i + 32) as usize;
        }
        assert_eq!(i as u64, cd_off + cd_size);
        out
    }

    fn files() -> Vec<(Entry, Vec<u8>)> {
        vec![
            (Entry { name: "a.txt".into(), size: 5, mtime: 1_764_000_000 }, b"hello".to_vec()),
            (Entry { name: "صورة.jpg".into(), size: 3000, mtime: 0 }, (0..3000).map(|i| (i % 251) as u8).collect()),
            (Entry { name: "empty".into(), size: 0, mtime: 1_764_000_000 }, vec![]),
        ]
    }

    #[test]
    fn stream_matches_plan_and_reads_back() {
        let f = files();
        let entries: Vec<Entry> = f.iter().map(|x| x.0.clone()).collect();
        let plan = Plan::new(&entries);
        let mut z = Vec::new();
        let n = plan.write(&mut z, |i| Ok(Box::new(io::Cursor::new(f[i].1.clone())))).unwrap();
        assert_eq!(n, plan.total());
        assert_eq!(z.len() as u64, plan.total());
        let back = read_zip(&z);
        assert_eq!(back.len(), 3);
        for ((name, data), (e, d)) in back.iter().zip(&f) {
            assert_eq!(name, &e.name);
            assert_eq!(data, d);
        }
    }

    #[test]
    fn zip64_when_needed() {
        let f = files();
        let entries: Vec<Entry> = f.iter().map(|x| x.0.clone()).collect();
        // Limit 1000: the 3000-byte entry needs ZIP64 sizes, later offsets and the end record too.
        let plan = Plan::with_limit(&entries, 1000);
        assert!(plan.zip64_end);
        let mut z = Vec::new();
        let n = plan.write_limit(&mut z, &mut |i| Ok(Box::new(io::Cursor::new(f[i].1.clone())) as Box<dyn Read>), 1000).unwrap();
        assert_eq!(n, plan.total());
        let back = read_zip(&z);
        assert_eq!(back[1].1, f[1].1);
        assert_eq!(back[2].0, "empty");
    }

    #[test]
    fn shrunk_and_missing_files_keep_the_length() {
        let entries = vec![Entry { name: "x".into(), size: 10, mtime: 0 }, Entry { name: "y".into(), size: 4, mtime: 0 }];
        let plan = Plan::new(&entries);
        let mut z = Vec::new();
        let n = plan
            .write(&mut z, |i| if i == 0 { Ok(Box::new(io::Cursor::new(b"abc".to_vec()))) } else { Err(io::Error::other("gone")) })
            .unwrap();
        assert_eq!(n, plan.total());
        let back = read_zip(&z);
        assert_eq!(back[0].1, b"abc\0\0\0\0\0\0\0".to_vec());
        assert_eq!(back[1].1, vec![0; 4]);
    }

    #[test]
    fn dos_dates_and_names() {
        // 2025-11-24 15:20:00 UTC
        let (t, d) = dos_time(1_763_997_600);
        assert_eq!(d >> 9, 2025 - 1980);
        assert_eq!((d >> 5) & 0xF, 11);
        assert_eq!(d & 0x1F, 24);
        assert_eq!(t >> 11, 15);
        assert_eq!((t >> 5) & 0x3F, 20);
        assert_eq!(dos_time(0), (0, 33));
        let n = unique_names(&["a.jpg".into(), "A.jpg".into(), "a.jpg".into(), "b".into(), "b".into()]);
        assert_eq!(n, vec!["a.jpg", "A (2).jpg", "a (3).jpg", "b", "b (2)"]);
    }
}
