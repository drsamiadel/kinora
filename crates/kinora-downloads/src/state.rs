//! What survives a restart: one JSON file per download in `%APPDATA%\Kinora\downloads\`
//! (`<id>.json`, written atomically): address, folder, final path, size, validators (ETag /
//! Last-Modified) and the progress of every segment.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::segment::{self, Segment};

/// State of a download in the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    /// Waiting for a free slot.
    #[default]
    Queued,
    /// Connecting / downloading / retrying.
    Downloading,
    /// Stopped by the user (resumable).
    Paused,
    /// Finished.
    Completed,
    /// Gave up (error kept in the record).
    Failed,
    /// Stopped by the user, partial data deleted.
    Canceled,
}

impl Status {
    /// English label (translate with `tr`).
    pub fn label(self) -> &'static str {
        match self {
            Status::Queued => "Queued",
            Status::Downloading => "Downloading",
            Status::Paused => "Paused",
            Status::Completed => "Completed",
            Status::Failed => "Failed",
            Status::Canceled => "Canceled",
        }
    }
    /// Queued or downloading.
    pub fn is_active(self) -> bool {
        matches!(self, Status::Queued | Status::Downloading)
    }
}

/// Kind of download.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// A file over HTTP(S), downloaded by Kinora itself.
    #[default]
    File,
    /// A video page downloaded with yt-dlp (see [`crate::video`]).
    Video,
}

/// One download, as saved on disk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    /// File format version.
    pub version: u32,
    /// Unique id (also the file name).
    pub id: u64,
    /// File or video page.
    pub kind: Kind,
    /// Current address (changed by "Refresh address").
    pub url: String,
    /// The address was refreshed since the last successful connection: on resume only the
    /// size must match (mirrors / CDNs send other validators).
    pub refreshed: bool,
    /// Folder chosen when the download was added (category subfolder not included).
    pub dir: PathBuf,
    /// Put the file into a category subfolder of `dir`.
    pub categorize: bool,
    /// File name (empty until the server answered).
    pub name: String,
    /// Final path, reserved once the name is known.
    pub path: Option<PathBuf>,
    /// Size in bytes when known.
    pub size: Option<u64>,
    /// `ETag` of the file.
    pub etag: Option<String>,
    /// `Last-Modified` of the file.
    pub last_modified: Option<String>,
    /// The server accepts ranges (multi-connection and resume).
    pub resumable: bool,
    /// Ranges and their progress (resumable downloads).
    pub segments: Vec<Segment>,
    /// Bytes written by a single-connection (non-resumable) download.
    pub written: u64,
    /// Wanted connections (1–16).
    pub connections: usize,
    /// List state.
    pub status: Status,
    /// Last error (English, translate with `tr`), with technical detail after `" — "`.
    pub error: Option<String>,
    /// Added (unix seconds).
    pub added: u64,
    /// Finished (unix seconds).
    pub finished: Option<u64>,
    /// SHA-256 of the finished file (hex), when computed.
    pub sha256: Option<String>,
    /// Video downloads: yt-dlp options.
    pub video: Option<crate::video::VideoJob>,
}

/// Current file format version.
pub const VERSION: u32 = 1;

impl Record {
    /// Bytes downloaded so far.
    pub fn downloaded(&self) -> u64 {
        if self.resumable && !self.segments.is_empty() {
            segment::downloaded(&self.segments)
        } else {
            self.written
        }
    }

    /// Forget all progress (the file changed, or the server stopped accepting ranges). The
    /// name and the reserved path are kept.
    pub fn reset_progress(&mut self) {
        self.size = None;
        self.etag = None;
        self.last_modified = None;
        self.resumable = false;
        self.segments.clear();
        self.written = 0;
        self.refreshed = false;
    }

    /// `<path>.kpart` while downloading.
    pub fn part(&self) -> Option<PathBuf> {
        self.path.as_deref().map(crate::naming::part_path)
    }
}

/// `<dir>\<id>.json`.
pub fn file_of(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id}.json"))
}

/// Save a record (atomic replace).
pub fn save(dir: &Path, rec: &Record) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let text = serde_json::to_string_pretty(rec).map_err(std::io::Error::other)?;
    let path = file_of(dir, rec.id);
    let tmp = dir.join(format!("{}.json.tmp", rec.id));
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// Delete a record's file.
pub fn delete(dir: &Path, id: u64) {
    let _ = std::fs::remove_file(file_of(dir, id));
}

/// Load every record in `dir`, oldest first. Unreadable files are skipped (and logged).
pub fn load_all(dir: &Path) -> Vec<Record> {
    let mut v: Vec<Record> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| {
            let text = std::fs::read_to_string(&p).ok()?;
            match serde_json::from_str::<Record>(text.trim_start_matches('\u{feff}')) {
                Ok(r) if r.id != 0 => Some(r),
                Ok(_) => None,
                Err(e) => {
                    log::warn!("downloads: skipping {}: {e}", p.display());
                    None
                }
            }
        })
        .collect();
    v.sort_by_key(|r| r.id);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_round_trip() {
        let dir = std::env::temp_dir().join(format!("kinora-dl-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = Record {
            version: VERSION,
            id: 42,
            url: "https://example.com/\u{645}.zip".into(),
            dir: PathBuf::from(r"C:\Users\x\Downloads"),
            name: "\u{645}\u{644}\u{641}.zip".into(),
            path: Some(PathBuf::from("C:\\Users\\x\\Downloads\\\u{645}.zip")),
            size: Some(10_000),
            etag: Some("\"abc\"".into()),
            last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".into()),
            resumable: true,
            segments: vec![Segment { start: 0, end: 5000, pos: 1234 }, Segment { start: 5000, end: 10_000, pos: 10_000 }],
            connections: 8,
            status: Status::Paused,
            added: 1_700_000_000,
            ..Default::default()
        };
        save(&dir, &rec).unwrap();
        let mut other = rec.clone();
        other.id = 7;
        other.status = Status::Completed;
        save(&dir, &other).unwrap();
        std::fs::write(dir.join("broken.json"), b"{not json").unwrap();
        let all = load_all(&dir);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0], other);
        assert_eq!(all[1], rec);
        assert_eq!(all[1].downloaded(), 1234 + 5000);
        delete(&dir, 7);
        assert_eq!(load_all(&dir).len(), 1);
        // unknown / missing fields fall back to defaults (older or newer versions)
        std::fs::write(dir.join("9.json"), br#"{"id": 9, "url": "https://a/b", "future": 1}"#).unwrap();
        let r = load_all(&dir).into_iter().find(|r| r.id == 9).unwrap();
        assert_eq!(r.status, Status::Queued);
        assert!(r.segments.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_keeps_name_and_path() {
        let mut r = Record { name: "a.bin".into(), path: Some("C:\\a.bin".into()), size: Some(5), resumable: true, segments: vec![Segment::new(0, 5)], written: 3, ..Default::default() };
        r.reset_progress();
        assert_eq!((r.name.as_str(), r.size, r.resumable, r.segments.len(), r.written), ("a.bin", None, false, 0, 0));
        assert!(r.path.is_some());
    }
}
