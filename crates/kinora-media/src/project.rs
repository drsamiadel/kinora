//! Everything needed to render a recording, loaded once.

use anyhow::Result;
use kinora_motion::Motion;
use kinora_project::*;
use kinora_render::{CursorAssets, SceneInputs};
use kinora_render::overlay::KeystrokeCache;
use std::sync::Arc;

pub struct LoadedProject {
    pub dir: ProjectDir,
    pub meta: RecordingMeta,
    pub events: InputEvents,
    pub frames: FrameIndex,
    pub cursors: CursorAssets,
    pub keystrokes: Arc<KeystrokeCache>,
    /// Text overlay bitmaps (shared with the editor's hit testing).
    pub texts: Arc<kinora_render::TextCache>,
}

impl LoadedProject {
    pub fn load(dir: &ProjectDir) -> Result<Self> {
        let meta = dir.read_meta()?;
        let events = dir.read_events()?;
        let frames = FrameIndex::new(meta.screen.load_times(dir), meta.screen.fps as f64);
        let cursors = CursorAssets::load(dir, &events);
        Ok(Self { dir: dir.clone(), meta, events, frames, cursors, keystrokes: Arc::new(KeystrokeCache::new()), texts: Arc::new(kinora_render::TextCache::new()) })
    }

    pub fn load_or_create_project(&self) -> Result<ProjectConfig> {
        match self.dir.read_project() {
            Ok(p) => Ok(p),
            Err(_) => {
                let mut p = ProjectConfig::new_for(&self.meta, self.dir.name());
                let (_, clicks) = kinora_motion::to_content_space(&self.events, self.meta.screen.crop);
                p.zooms = kinora_motion::auto_zoom_segments(&clicks, self.meta.duration, p.zoom.default_amount, 1);
                if self.meta.camera.is_none() {
                    p.camera.hidden = true;
                }
                self.dir.write_project(&p)?;
                Ok(p)
            }
        }
    }

    pub fn motion(&self, p: &ProjectConfig) -> Motion {
        let (w, h) = kinora_render::output_size(&self.meta, p.aspect, 1080);
        Motion::build(&self.events, self.meta.screen.crop, self.meta.duration, p, w as f64 / h.max(1) as f64, self.meta.camera.is_some())
    }

    pub fn scene_inputs<'a>(
        &'a self,
        project: &'a ProjectConfig,
        motion: &'a Motion,
        has_camera: bool,
        camera_size: (u32, u32),
        frame_dt: f64,
    ) -> SceneInputs<'a> {
        SceneInputs {
            meta: &self.meta,
            project,
            motion,
            cursors: &self.cursors,
            keys: &self.events.keys,
            keystrokes: Some(&self.keystrokes),
            texts: Some(&self.texts),
            burn_captions: true,
            has_camera_frame: has_camera,
            camera_size,
            frame_dt,
        }
    }

    /// Screen decode size for a given max width (keeps aspect, even dims).
    pub fn screen_decode_size(&self, max_w: u32) -> (u32, u32) {
        let (w, h) = (self.meta.screen.width, self.meta.screen.height);
        if w <= max_w {
            return (w & !1, h & !1);
        }
        let s = max_w as f64 / w as f64;
        (((w as f64 * s) as u32) & !1, ((h as f64 * s) as u32) & !1)
    }

    pub fn camera_frame_index(&self, t: f64) -> Option<u64> {
        let c = self.meta.camera.as_ref()?;
        let ct = t - c.offset;
        if ct < 0.0 {
            return Some(0);
        }
        Some((ct * c.fps as f64).floor() as u64)
    }
}
