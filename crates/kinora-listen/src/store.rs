//! `%APPDATA%\Kinora\listen.json`: the last item and where the user stopped (resume later), the
//! volume and speed, and an opted-in playlist queue.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::resolve::{Chapter, Entry};

/// What is remembered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    /// Page address of the last item (`""` = none).
    pub page_url: String,
    /// Its title.
    pub title: String,
    /// Its channel.
    pub channel: String,
    /// Its thumbnail address.
    pub thumbnail: Option<String>,
    /// Its length (s).
    pub duration: Option<f64>,
    /// Its chapters.
    pub chapters: Vec<Chapter>,
    /// Where the user stopped (s).
    pub position: f64,
    /// It played to the end.
    pub finished: bool,
    /// Volume 0..=1.
    pub volume: f32,
    /// Speed 0.75..=2.
    pub speed: f32,
    /// Playlist queue (empty = none).
    pub queue: Vec<Entry>,
    /// Index of the last item in `queue`.
    pub queue_pos: Option<usize>,
    /// Playlist title.
    pub playlist_title: String,
}

impl Default for Saved {
    fn default() -> Saved {
        Saved {
            page_url: String::new(),
            title: String::new(),
            channel: String::new(),
            thumbnail: None,
            duration: None,
            chapters: Vec::new(),
            position: 0.0,
            finished: false,
            volume: 0.8,
            speed: 1.0,
            queue: Vec::new(),
            queue_pos: None,
            playlist_title: String::new(),
        }
    }
}

impl Saved {
    /// Is there an item to resume?
    pub fn has_item(&self) -> bool {
        self.page_url.starts_with("http")
    }

    /// Where "Continue" starts: a few seconds before the stop (context), from the start when it
    /// was finished or almost.
    pub fn resume_position(&self) -> f64 {
        if self.finished || self.duration.is_some_and(|d| self.position >= d - 10.0) {
            return 0.0;
        }
        (self.position - 3.0).max(0.0)
    }

    /// Values read back from disk made safe.
    fn sanitized(mut self) -> Saved {
        if !self.volume.is_finite() {
            self.volume = 0.8;
        }
        self.volume = self.volume.clamp(0.0, 1.0);
        self.speed = crate::clamp_speed(self.speed);
        if !self.position.is_finite() || self.position < 0.0 {
            self.position = 0.0;
        }
        if self.queue_pos.is_some_and(|p| p >= self.queue.len()) {
            self.queue_pos = None;
        }
        self
    }
}

/// `%APPDATA%\Kinora\listen.json`.
pub fn path() -> PathBuf {
    kinora_shell_core::util::data_dir().join("listen.json")
}

/// Read a saved state (None when missing or unreadable).
pub fn load_from(p: &Path) -> Option<Saved> {
    let text = std::fs::read_to_string(p).ok()?;
    serde_json::from_str::<Saved>(text.trim_start_matches('\u{feff}')).ok().map(Saved::sanitized)
}

/// Write the state (through a temporary file, so a crash never leaves half a file).
pub fn save_to(p: &Path, s: &Saved) -> std::io::Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(s).map_err(std::io::Error::other)?)?;
    std::fs::rename(&tmp, p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_resume_rules() {
        let dir = std::env::temp_dir().join(format!("kinora-listen-test-{}", std::process::id()));
        let p = dir.join("listen.json");
        assert!(load_from(&p).is_none());
        let s = Saved {
            page_url: "https://www.youtube.com/watch?v=x".into(),
            title: "محاضرة".into(),
            duration: Some(600.0),
            position: 123.0,
            chapters: vec![Chapter { start: 0.0, end: 60.0, title: "A".into() }],
            queue: vec![Entry { url: "https://youtu.be/x".into(), title: "x".into(), id: "x".into() }],
            queue_pos: Some(0),
            speed: 1.5,
            ..Default::default()
        };
        save_to(&p, &s).unwrap();
        assert_eq!(load_from(&p), Some(s.clone()));
        assert!(s.has_item());
        assert_eq!(s.resume_position(), 120.0);
        assert_eq!(Saved { position: 595.0, ..s.clone() }.resume_position(), 0.0, "almost finished: from the start");
        assert_eq!(Saved { finished: true, ..s.clone() }.resume_position(), 0.0);
        assert_eq!(Saved { position: 1.0, ..s.clone() }.resume_position(), 0.0);
        // Unknown fields, missing fields and bad values.
        std::fs::write(&p, r#"{"page_url":"https://a","speed":9,"volume":-1,"position":-5,"queue_pos":3,"future":1}"#).unwrap();
        let l = load_from(&p).unwrap();
        assert_eq!((l.speed, l.volume, l.position, l.queue_pos), (2.0, 0.0, 0.0, None));
        std::fs::write(&p, "garbage").unwrap();
        assert!(load_from(&p).is_none());
        assert!(!Saved::default().has_item());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
