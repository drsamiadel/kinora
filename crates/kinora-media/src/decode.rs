//! Sequential frame decoder backed by an ffmpeg child process (rawvideo RGBA on stdout).

use anyhow::{anyhow, Result};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};

pub struct VideoDecoder {
    path: PathBuf,
    fps: f64,
    pub width: u32,
    pub height: u32,
    child: Option<(Child, ChildStdout)>,
    /// Index of the frame that the next read returns.
    next: u64,
    last: Option<(u64, Vec<u8>)>,
    eof: bool,
}

impl VideoDecoder {
    /// `fps` is the nominal (CFR) rate of the file. Output is scaled to `width`x`height`.
    pub fn new(path: &Path, fps: f64, width: u32, height: u32) -> Self {
        Self { path: path.to_path_buf(), fps, width, height, child: None, next: 0, last: None, eof: false }
    }

    fn spawn(&mut self, start: u64) -> Result<()> {
        self.kill();
        let t = start as f64 / self.fps;
        let mut cmd = kinora_project::tool_command("ffmpeg");
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
        if t > 0.0 {
            cmd.args(["-ss", &format!("{:.6}", t)]);
        }
        cmd.arg("-i").arg(&self.path);
        cmd.args(["-an", "-sn", "-fps_mode", "passthrough"])
            .args(["-vf", &format!("scale={}:{}:flags=bicubic", self.width, self.height)])
            .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| anyhow!("ffmpeg not found: {e}"))?;
        let out = child.stdout.take().unwrap();
        self.child = Some((child, out));
        self.next = start;
        self.eof = false;
        Ok(())
    }

    fn kill(&mut self) {
        if let Some((mut c, _)) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn read_one(&mut self) -> Result<Option<Vec<u8>>> {
        let n = (self.width * self.height * 4) as usize;
        let Some((_, out)) = self.child.as_mut() else { return Ok(None) };
        let mut buf = vec![0u8; n];
        let mut got = 0;
        while got < n {
            match out.read(&mut buf[got..]) {
                Ok(0) => {
                    self.eof = true;
                    return Ok(None);
                }
                Ok(k) => got += k,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Some(buf))
    }

    /// Frame `index` (or the last frame of the file if past the end).
    pub fn frame(&mut self, index: u64) -> Result<Option<&[u8]>> {
        if let Some((li, _)) = &self.last {
            if *li == index {
                return Ok(self.last.as_ref().map(|l| l.1.as_slice()));
            }
            if self.eof && index >= *li {
                return Ok(self.last.as_ref().map(|l| l.1.as_slice()));
            }
        }
        let need_seek = self.child.is_none() || index < self.next || index > self.next + 45;
        if need_seek {
            self.spawn(index)?;
        }
        while self.next <= index {
            match self.read_one()? {
                Some(f) => {
                    self.last = Some((self.next, f));
                    self.next += 1;
                }
                None => break,
            }
        }
        if self.last.is_none() && index > 0 {
            // seeking past the end produced nothing: fall back to the very last frame
            self.spawn(index.saturating_sub(2))?;
            while let Some(f) = self.read_one()? {
                self.last = Some((self.next, f));
                self.next += 1;
            }
        }
        Ok(self.last.as_ref().map(|l| l.1.as_slice()))
    }
}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Grab one frame as a JPEG thumbnail.
pub fn thumbnail(video: &Path, out: &Path, width: u32) -> Result<()> {
    let st = kinora_project::tool_command("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-ss", "0.5", "-i"])
        .arg(video)
        .args(["-frames:v", "1", "-vf", &format!("scale={width}:-2"), "-q:v", "4"])
        .arg(out)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !st.success() {
        // very short recordings: take the first frame
        kinora_project::tool_command("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(video)
            .args(["-frames:v", "1", "-vf", &format!("scale={width}:-2"), "-q:v", "4"])
            .arg(out)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
    }
    Ok(())
}
