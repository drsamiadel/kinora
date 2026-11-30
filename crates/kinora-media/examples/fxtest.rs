//! cargo run -p kinora-media --example fxtest -- <recording dir> <out dir>
//! Renders stills + a full export with every V1 feature switched on (project.json is not modified).
use kinora_project::*;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

fn still(lp: &kinora_media::LoadedProject, p: &ProjectConfig, t: f64, out: &std::path::Path) -> anyhow::Result<()> {
    let dir = &lp.dir;
    let motion = lp.motion(p);
    let mut r = kinora_render::Renderer::new()?;
    let (w, h) = kinora_render::output_size(&lp.meta, p.aspect, 720);
    let (sw, sh) = lp.screen_decode_size(1920);
    let mut dec = kinora_media::VideoDecoder::new(&dir.file("screen.mp4"), lp.meta.screen.fps as f64, sw, sh);
    let f = dec.frame(lp.frames.frame_at(t))?.unwrap().to_vec();
    r.set_screen(&kinora_render::Image::new(sw, sh, f));
    let mut cam = false;
    if let Some(c) = &lp.meta.camera {
        let mut cd = kinora_media::VideoDecoder::new(&dir.file(&c.file), c.fps as f64, c.width, c.height);
        if let Some(f) = cd.frame(lp.camera_frame_index(t).unwrap())? {
            r.set_camera(&kinora_render::Image::new(c.width, c.height, f.to_vec()));
            cam = true;
        }
    }
    let inputs = lp.scene_inputs(p, &motion, cam, lp.meta.camera.as_ref().map(|c| (c.width, c.height)).unwrap_or((1, 1)), 1.0 / 30.0);
    let scene = kinora_render::build_scene(&inputs, t, w, h);
    let px = r.render(&scene)?;
    image::RgbaImage::from_raw(w, h, px).unwrap().save(out)?;
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let dir = ProjectDir::new(std::env::args().nth(1).expect("dir"));
    let out = PathBuf::from(std::env::args().nth(2).expect("out dir"));
    std::fs::create_dir_all(&out)?;
    let lp = kinora_media::LoadedProject::load(&dir)?;
    let mut p = lp.load_or_create_project()?;
    let d = lp.meta.duration;
    println!("duration {d:.2}s, camera {}", lp.meta.camera.is_some());
    p.camera.hidden = lp.meta.camera.is_none();
    p.effects = vec![
        EffectSegment { id: 1, start: 0.0, end: d * 0.3, kind: EffectKind::Blur, rect: RectF { x: 0.05, y: 0.05, w: 0.4, h: 0.3 }, strength: 0.7 },
        EffectSegment { id: 2, start: 0.0, end: d * 0.3, kind: EffectKind::Pixelate, rect: RectF { x: 0.55, y: 0.6, w: 0.4, h: 0.3 }, strength: 0.5 },
        EffectSegment { id: 3, start: d * 0.35, end: d * 0.6, kind: EffectKind::Highlight, rect: RectF { x: 0.3, y: 0.3, w: 0.4, h: 0.4 }, strength: 0.6 },
        EffectSegment { id: 4, start: d * 0.6, end: d * 0.8, kind: EffectKind::RawCursor, rect: RectF::UNIT, strength: 0.5 },
    ];
    p.layouts = vec![LayoutSegment { id: 1, start: d * 0.65, end: d * 0.95, kind: LayoutKind::SideBySide }];
    if let Some(z) = p.zooms.first_mut() {
        z.mode = ZoomMode::Follow;
    }
    p.cursor.click_sound = true;
    p.audio.voice = VoicePreset::Studio.fx();
    p.audio.voice.fade_in = 0.5;
    p.audio.voice.fade_out = 0.5;
    for (i, t) in [0.15, 0.47, 0.82].iter().enumerate() {
        let path = out.join(format!("fx-{i}.png"));
        still(&lp, &p, d * t, &path)?;
        println!("still {}", path.display());
    }
    // vertical output: side by side stacks
    let mut pv = p.clone();
    pv.aspect = Aspect::Vertical;
    still(&lp, &pv, d * 0.82, &out.join("fx-vertical.png"))?;
    p.export.resolution = 720;
    p.export.fps = 30;
    let o = out.join("fx-export.mp4");
    let t0 = std::time::Instant::now();
    kinora_media::export(&dir, &p, &o, &AtomicBool::new(false), |pr| eprint!("\r{} {}/{}   ", pr.stage, pr.done, pr.total))?;
    println!("\nexported {} in {:.1}s", o.display(), t0.elapsed().as_secs_f64());
    Ok(())
}
