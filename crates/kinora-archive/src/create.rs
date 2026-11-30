//! New archives: ZIP (Deflate, optional AES-256), 7z (LZMA2, optional AES-256 with encrypted
//! names), TAR.GZ and TAR.ZST. Links are not followed (and not stored). The archive is written
//! to a temporary file next to the destination and renamed at the end; an existing file is never
//! replaced (a free name like `x (2).zip` is used).

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::extract::{unique_path, Control};
use crate::{safety, Error};

/// Formats Kinora can write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CreateFormat {
    /// ZIP, Deflate.
    Zip,
    /// 7z, LZMA2.
    SevenZ,
    /// tar + gzip.
    TarGz,
    /// tar + Zstandard.
    TarZst,
}

impl CreateFormat {
    /// Every format, in UI order.
    pub const ALL: [CreateFormat; 4] = [CreateFormat::Zip, CreateFormat::SevenZ, CreateFormat::TarGz, CreateFormat::TarZst];

    /// Extension with the dot.
    pub fn ext(self) -> &'static str {
        match self {
            CreateFormat::Zip => ".zip",
            CreateFormat::SevenZ => ".7z",
            CreateFormat::TarGz => ".tar.gz",
            CreateFormat::TarZst => ".tar.zst",
        }
    }

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            CreateFormat::Zip => "ZIP",
            CreateFormat::SevenZ => "7z",
            CreateFormat::TarGz => "TAR.GZ",
            CreateFormat::TarZst => "TAR.ZST",
        }
    }

    /// Can it be password protected?
    pub fn password(self) -> bool {
        matches!(self, CreateFormat::Zip | CreateFormat::SevenZ)
    }
}

/// A new archive.
#[derive(Clone, Debug)]
pub struct CreateRequest {
    /// Files and folders to add (folders with everything inside).
    pub inputs: Vec<PathBuf>,
    /// Archive to write (a free name is used when it exists).
    pub dest: PathBuf,
    /// Format.
    pub format: CreateFormat,
    /// 0 (store / fastest) ..= 9 (smallest).
    pub level: u32,
    /// Password (ZIP: AES-256; 7z: AES-256).
    pub password: Option<String>,
    /// 7z: encrypt the file names too (needs a password).
    pub encrypt_names: bool,
}

/// One thing to add.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Source on disk.
    pub src: PathBuf,
    /// Name in the archive (`/`-separated).
    pub name: String,
    /// A folder.
    pub is_dir: bool,
    /// Size in bytes.
    pub size: u64,
    /// Last change.
    pub modified: Option<SystemTime>,
}

/// Everything that will be added.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    /// Items in archive order.
    pub items: Vec<Item>,
    /// Sum of the file sizes.
    pub total: u64,
    /// Links / junctions left out.
    pub skipped_links: Vec<PathBuf>,
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| {
        // A drive root: "C"
        p.display().to_string().trim_end_matches(['\\', ':', '/']).to_owned()
    })
}

/// Walk the inputs (not following links); `exclude` (the archive being written) is left out.
pub fn plan(inputs: &[PathBuf], exclude: &[PathBuf]) -> Plan {
    let mut plan = Plan::default();
    let same = |a: &Path, b: &Path| a.as_os_str().eq_ignore_ascii_case(b.as_os_str());
    fn walk(dir: &Path, prefix: &str, plan: &mut Plan, exclude: &[PathBuf], same: &dyn Fn(&Path, &Path) -> bool) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut kids: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        kids.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
        for k in kids {
            if exclude.iter().any(|x| same(x, &k)) {
                continue;
            }
            let name = format!("{prefix}/{}", file_name(&k));
            add(&k, name, plan, exclude, same);
        }
    }
    fn add(p: &Path, name: String, plan: &mut Plan, exclude: &[PathBuf], same: &dyn Fn(&Path, &Path) -> bool) {
        if safety::is_link(p) {
            plan.skipped_links.push(p.to_path_buf());
            return;
        }
        let Ok(m) = std::fs::metadata(p) else { return };
        if m.is_dir() {
            plan.items.push(Item { src: p.to_path_buf(), name: name.clone(), is_dir: true, size: 0, modified: m.modified().ok() });
            walk(p, &name, plan, exclude, same);
        } else {
            plan.total += m.len();
            plan.items.push(Item { src: p.to_path_buf(), name, is_dir: false, size: m.len(), modified: m.modified().ok() });
        }
    }
    let mut seen = std::collections::HashSet::new();
    for i in inputs {
        let mut name = file_name(i);
        // Two inputs with the same name (from different folders): keep both.
        let mut n = 2;
        while !seen.insert(name.to_lowercase()) {
            name = format!("{} ({n})", file_name(i));
            n += 1;
        }
        add(i, name, &mut plan, exclude, &same);
    }
    plan
}

/// Default archive path for `inputs`: one input → its name (a file without its extension),
/// several → the name of their folder; next to the first input, a free name.
pub fn default_dest(inputs: &[PathBuf], fmt: CreateFormat) -> PathBuf {
    let Some(first) = inputs.first() else { return PathBuf::from(format!("Archive{}", fmt.ext())) };
    let parent = first.parent().map(Path::to_path_buf).unwrap_or_default();
    let base = if inputs.len() == 1 {
        if first.is_dir() {
            file_name(first)
        } else {
            let n = file_name(first);
            match n.rfind('.') {
                Some(i) if i > 0 => n[..i].to_owned(),
                _ => n,
            }
        }
    } else {
        parent.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Archive".into())
    };
    let base = if base.trim().is_empty() { "Archive".to_owned() } else { base };
    unique_path(&parent.join(format!("{base}{}", fmt.ext())))
}

/// Result of [`create`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Created {
    /// The archive written.
    pub path: PathBuf,
    /// Files added.
    pub files: u64,
    /// Folders added.
    pub dirs: u64,
    /// Bytes read from the inputs.
    pub bytes: u64,
    /// Size of the archive.
    pub size: u64,
    /// Links left out.
    pub skipped_links: Vec<PathBuf>,
}

/// Reader that reports bytes to the control (and stops on cancel).
struct Tick<'a, R> {
    inner: R,
    ctrl: &'a Control,
}

impl<R: Read> Read for Tick<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.ctrl.cancelled() {
            return Err(std::io::Error::other("kinora: cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.ctrl.add(n as u64);
        Ok(n)
    }
}

/// Opens its file on the first read (a solid 7z block streams many files one after another).
struct Lazy<'a> {
    path: PathBuf,
    file: Option<File>,
    ctrl: &'a Control,
    name: String,
    finished: bool,
}

impl Read for Lazy<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.ctrl.cancelled() {
            return Err(std::io::Error::other("kinora: cancelled"));
        }
        if self.finished {
            return Ok(0);
        }
        if self.file.is_none() {
            self.ctrl.set_current(&self.name);
            self.file = Some(File::open(&self.path)?);
        }
        let n = self.file.as_mut().map_or(Ok(0), |f| f.read(buf))?;
        if n == 0 {
            self.ctrl.file_done();
            self.file = None;
            self.finished = true;
        }
        self.ctrl.add(n as u64);
        Ok(n)
    }
}

fn io_err(e: std::io::Error, ctrl: &Control) -> Error {
    if ctrl.cancelled() {
        Error::Cancelled
    } else {
        Error::Io(e.to_string())
    }
}

/// Write the archive.
pub fn create(req: &CreateRequest, ctrl: &Control) -> Result<Created, Error> {
    let dest = unique_path(&req.dest);
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = dest.with_file_name(format!(".{name}.kinora-part"));
    let plan = plan(&req.inputs, &[dest.clone(), temp.clone()]);
    if plan.items.is_empty() {
        return Err(Error::Io("nothing to add".into()));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    ctrl.reset(Some(plan.total));
    let pw = req.password.as_deref().filter(|p| !p.is_empty() && req.format.password());
    let level = req.level.min(9);
    let r = match req.format {
        CreateFormat::Zip => write_zip(&temp, &plan, level, pw, ctrl),
        CreateFormat::SevenZ => write_7z(&temp, &plan, level, pw, req.encrypt_names, ctrl),
        CreateFormat::TarGz | CreateFormat::TarZst => write_tar(&temp, &plan, req.format, level, ctrl),
    };
    if let Err(e) = r {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    // Still free? (another program may have made it meanwhile)
    let dest = unique_path(&dest);
    std::fs::rename(&temp, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        Error::Io(format!("{}: {e}", dest.display()))
    })?;
    let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    Ok(Created {
        path: dest,
        files: plan.items.iter().filter(|i| !i.is_dir).count() as u64,
        dirs: plan.items.iter().filter(|i| i.is_dir).count() as u64,
        bytes: plan.total,
        size,
        skipped_links: plan.skipped_links,
    })
}

fn zip_time(t: Option<SystemTime>) -> Option<zip::DateTime> {
    let l = crate::wintime::to_local(t?)?;
    zip::DateTime::from_date_and_time(l.year.clamp(1980, 2107), l.month, l.day, l.hour, l.minute, l.second.min(58)).ok()
}

fn write_zip(temp: &Path, plan: &Plan, level: u32, pw: Option<&str>, ctrl: &Control) -> Result<(), Error> {
    use zip::write::SimpleFileOptions;
    let f = std::fs::OpenOptions::new().write(true).create_new(true).open(temp)?;
    let mut z = zip::ZipWriter::new(BufWriter::with_capacity(256 * 1024, f));
    let zerr = |e: zip::result::ZipError| match e {
        zip::result::ZipError::Io(e) => io_err(e, ctrl),
        e => Error::Io(e.to_string()),
    };
    for it in &plan.items {
        ctrl.check()?;
        let mut o = SimpleFileOptions::default();
        if let Some(t) = zip_time(it.modified) {
            o = o.last_modified_time(t);
        }
        if it.is_dir {
            z.add_directory(format!("{}/", it.name), o).map_err(zerr)?;
            continue;
        }
        o = if level == 0 { o.compression_method(zip::CompressionMethod::Stored) } else { o.compression_method(zip::CompressionMethod::Deflated).compression_level(Some(level as i64)) };
        o = o.large_file(it.size >= 0xFFFF_FFFF);
        if let Some(p) = pw {
            o = o.with_aes_encryption(zip::AesMode::Aes256, p);
        }
        ctrl.set_current(&it.name);
        z.start_file(it.name.as_str(), o).map_err(zerr)?;
        let src = File::open(&it.src).map_err(|e| Error::Io(format!("{}: {e}", it.src.display())))?;
        let mut t = Tick { inner: std::io::BufReader::with_capacity(256 * 1024, src), ctrl };
        std::io::copy(&mut t, &mut z).map_err(|e| io_err(e, ctrl))?;
        ctrl.file_done();
    }
    let mut w = z.finish().map_err(zerr)?;
    w.flush()?;
    Ok(())
}

fn write_7z(temp: &Path, plan: &Plan, level: u32, pw: Option<&str>, encrypt_names: bool, ctrl: &Control) -> Result<(), Error> {
    use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, SourceReader};
    let f = std::fs::OpenOptions::new().write(true).create_new(true).open(temp)?;
    let mut w = ArchiveWriter::new(BufWriter::with_capacity(256 * 1024, f)).map_err(|e| Error::Io(e.to_string()))?;
    let codec: EncoderConfiguration = if level == 0 { EncoderMethod::COPY.into() } else { Lzma2Options::from_level(level).into() };
    let methods: Vec<EncoderConfiguration> = match pw {
        Some(p) => vec![AesEncoderOptions::new(sevenz_rust2::Password::new(p)).into(), codec],
        None => vec![codec],
    };
    w.set_content_methods(methods);
    w.set_encrypt_header(pw.is_some() && encrypt_names);
    let szerr = |e: sevenz_rust2::Error| match e {
        sevenz_rust2::Error::Io(e, _) => io_err(e, ctrl),
        e => {
            if ctrl.cancelled() {
                Error::Cancelled
            } else {
                Error::Io(e.to_string())
            }
        }
    };
    let entry = |it: &Item| {
        let mut e = if it.is_dir { ArchiveEntry::new_directory(&it.name) } else { ArchiveEntry::new_file(&it.name) };
        if let Some(t) = it.modified.and_then(|t| sevenz_rust2::NtTime::try_from(t).ok()) {
            e.last_modified_date = t;
            e.has_last_modified_date = true;
        }
        e
    };
    // Folders and empty files have no data.
    for it in plan.items.iter().filter(|i| i.is_dir || i.size == 0) {
        ctrl.check()?;
        w.push_archive_entry::<&[u8]>(entry(it), None).map_err(szerr)?;
        if !it.is_dir {
            ctrl.file_done();
        }
    }
    // Files in solid blocks of up to 256 MB / 2000 files (good ratio, bounded re-read cost).
    let files: Vec<&Item> = plan.items.iter().filter(|i| !i.is_dir && i.size > 0).collect();
    let mut start = 0;
    while start < files.len() {
        ctrl.check()?;
        let (mut end, mut bytes) = (start, 0u64);
        while end < files.len() && (end == start || (bytes + files[end].size <= 256 << 20 && end - start < 2000)) {
            bytes += files[end].size;
            end += 1;
        }
        let entries: Vec<ArchiveEntry> = files[start..end].iter().map(|it| entry(it)).collect();
        let readers: Vec<SourceReader<Lazy>> = files[start..end].iter().map(|it| SourceReader::new(Lazy { path: it.src.clone(), file: None, ctrl, name: it.name.clone(), finished: false })).collect();
        w.push_archive_entries(entries, readers).map_err(szerr)?;
        start = end;
    }
    let mut out = w.finish().map_err(|e| io_err(e, ctrl))?;
    out.flush()?;
    Ok(())
}

fn write_tar(temp: &Path, plan: &Plan, fmt: CreateFormat, level: u32, ctrl: &Control) -> Result<(), Error> {
    let f = std::fs::OpenOptions::new().write(true).create_new(true).open(temp)?;
    let out = BufWriter::with_capacity(256 * 1024, f);
    match fmt {
        CreateFormat::TarGz => {
            let gz = flate2::write::GzEncoder::new(out, flate2::Compression::new(level));
            let gz = tar_into(gz, plan, ctrl)?;
            gz.finish().map_err(|e| io_err(e, ctrl))?.flush()?;
        }
        _ => {
            // zstd levels 1..=19: map 0..=9 onto 1..=19.
            let zl = (1 + level as i32 * 2).min(19);
            let z = zstd::Encoder::new(out, zl).map_err(|e| io_err(e, ctrl))?;
            let z = tar_into(z, plan, ctrl)?;
            z.finish().map_err(|e| io_err(e, ctrl))?.flush()?;
        }
    }
    Ok(())
}

fn tar_into<W: Write>(w: W, plan: &Plan, ctrl: &Control) -> Result<W, Error> {
    let mut b = tar::Builder::new(w);
    b.follow_symlinks(false);
    for it in &plan.items {
        ctrl.check()?;
        let mut h = tar::Header::new_gnu();
        let mtime = it.modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
        h.set_mtime(mtime);
        if it.is_dir {
            h.set_entry_type(tar::EntryType::Directory);
            h.set_mode(0o755);
            h.set_size(0);
            b.append_data(&mut h, format!("{}/", it.name), std::io::empty()).map_err(|e| io_err(e, ctrl))?;
        } else {
            ctrl.set_current(&it.name);
            h.set_entry_type(tar::EntryType::Regular);
            h.set_mode(0o644);
            h.set_size(it.size);
            let src = File::open(&it.src).map_err(|e| Error::Io(format!("{}: {e}", it.src.display())))?;
            // The header promised `size` bytes: never more (a file that grew is cut).
            let t = Tick { inner: std::io::BufReader::new(src).take(it.size), ctrl };
            b.append_data(&mut h, &it.name, t).map_err(|e| io_err(e, ctrl))?;
            ctrl.file_done();
        }
    }
    b.into_inner().map_err(|e| io_err(e, ctrl))
}

/// Paths for "Add to <name>.zip" from the Explorer menu.
pub fn quick_request(inputs: Vec<PathBuf>, fmt: CreateFormat) -> CreateRequest {
    let dest = default_dest(&inputs, fmt);
    CreateRequest { inputs, dest, format: fmt, level: if fmt == CreateFormat::SevenZ { 5 } else { 6 }, password: None, encrypt_names: false }
}

/// Is `p` a valid archive name for `fmt` (adds the extension when missing)?
pub fn with_ext(name: &str, fmt: CreateFormat) -> String {
    let n = name.trim();
    if n.to_lowercase().ends_with(fmt.ext()) {
        n.to_owned()
    } else {
        format!("{n}{}", fmt.ext())
    }
}
