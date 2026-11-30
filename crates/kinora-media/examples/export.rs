//! cargo run -p kinora-media --example export -- <recording dir> [frame.png at t]
use kinora_project::*;
use std::sync::atomic::AtomicBool;

fn main() -> anyhow::Result<()> {
    let dir = ProjectDir::new(std::env::args().nth(1).expect("dir"));
    let lp = kinora_media::LoadedProject::load(&dir)?;
    let mut p = lp.load_or_create_project()?;
    if let Some(t) = std::env::args().nth(2) {
        // render a single still for visual checks
        let t: f64 = t.parse()?;
        let motion = lp.motion(&p);
        let mut r = kinora_render::Renderer::new()?;
        let (w, h) = kinora_render::output_size(&lp.meta, p.aspect, 720);
        let (sw, sh) = lp.screen_decode_size(1920);
        let mut dec = kinora_media::VideoDecoder::new(&dir.file("screen.mp4"), lp.meta.screen.fps as f64, sw, sh);
        let f = dec.frame(lp.frames.frame_at(t))?.unwrap().to_vec();
        r.set_screen(&kinora_render::Image::new(sw, sh, f));
        let mut cam = false;
        if let Some(c) = &lp.meta.camera {
            let mut cd = kinora_media::VideoDecoder::new(&dir.file(&c.file), c.fps as f64, c.width, c.height);
            if let Some(f) = cd.frame(lp.camera_frame_index(t).unwrap())? { r.set_camera(&kinora_render::Image::new(c.width, c.height, f.to_vec())); cam = true; }
        }
        p.camera.hidden = !cam;
        let inputs = lp.scene_inputs(&p, &motion, cam, lp.meta.camera.as_ref().map(|c| (c.width, c.height)).unwrap_or((1,1)), 1.0/30.0);
        let scene = kinora_render::build_scene(&inputs, t, w, h);
        let px = r.render(&scene)?;
        image::RgbaImage::from_raw(w, h, px).unwrap().save("still.png")?;
        println!("wrote still.png {w}x{h} adapter={}", r.adapter_name);
        return Ok(());
    }
    p.export.resolution = 720;
    p.export.fps = 30;
    let out = dir.file("test-export.mp4");
    let t0 = std::time::Instant::now();
    kinora_media::export(&dir, &p, &out, &AtomicBool::new(false), |pr| eprint!("\r{} {}/{}", pr.stage, pr.done, pr.total))?;
    println!("\nexported {} in {:.1}s", out.display(), t0.elapsed().as_secs_f64());
    Ok(())
}
