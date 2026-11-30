//! Text overlays + captions through the real export pipeline (GPU compositor + ffmpeg).
//! `KINORA_TEST_DIR=<dir> cargo test -p kinora-media --test text_export -- --ignored --nocapture`

use kinora_project::*;
use std::sync::atomic::AtomicBool;

#[test]
#[ignore]
fn exports_text_and_captions() {
    let root = std::path::PathBuf::from(std::env::var("KINORA_TEST_DIR").expect("KINORA_TEST_DIR")).join("text-export-test");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let st = tool_command("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30:duration=3", "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "2"])
        .arg(root.join("screen.mp4"))
        .status()
        .unwrap();
    assert!(st.success());
    let dir = ProjectDir::new(&root);
    let meta = RecordingMeta {
        version: 1,
        app_version: "test".into(),
        created_unix: 0,
        platform: "windows".into(),
        screen: ScreenMeta { file: "screen.mp4".into(), width: 640, height: 360, fps: 30, crop: RectF::UNIT, scale: 1.0, times_file: None },
        camera: None,
        mic: None,
        system_audio: None,
        duration: 3.0,
        pauses: vec![],
    };
    dir.write_meta(&meta).unwrap();
    let mut p = ProjectConfig::new_for(&meta, "text test".into());
    p.zooms.clear();
    p.export.resolution = 720;
    p.export.fps = 30;
    p.export.format = ExportFormat::Mp4;
    p.export.rate = RateMode::Medium;
    p.export.burn_captions = true;
    p.export.subtitle_files = true;
    let mut title = TextStyle::title();
    title.place(HAlign::Center, VAlign::Top);
    p.texts.push(TextItem { id: 1, start: 0.0, end: 3.0, text: "مرحبا بكم في Kinora".into(), style: title, caption: false });
    p.texts.push(TextItem { id: 2, start: 0.5, end: 2.5, text: "Hello captions\nsecond line".into(), style: TextStyle::captions(), caption: true });
    dir.write_project(&p).unwrap();

    let out = root.join("out.mp4");
    kinora_media::export(&dir, &p, &out, &AtomicBool::new(false), |_| {}).unwrap();
    assert!(std::fs::metadata(&out).unwrap().len() > 10_000);
    let srt = std::fs::read_to_string(root.join("out.srt")).unwrap();
    eprintln!("srt:\n{srt}");
    assert!(srt.contains("00:00:00,500 --> 00:00:02,500") && srt.contains("Hello captions"));
    assert!(root.join("out.vtt").exists());

    // The same video without texts, to compare pixels.
    let mut bare = p.clone();
    bare.texts.clear();
    let out0 = root.join("bare.mp4");
    kinora_media::export(&dir, &bare, &out0, &AtomicBool::new(false), |_| {}).unwrap();
    let frame = |video: &std::path::Path, png: &std::path::Path| {
        let st = tool_command("ffmpeg").args(["-hide_banner", "-loglevel", "error", "-y", "-ss", "1.5", "-i"]).arg(video).args(["-frames:v", "1"]).arg(png).status().unwrap();
        assert!(st.success());
        image::open(png).unwrap().to_rgba8()
    };
    let img = frame(&out, &root.join("frame.png"));
    let img0 = frame(&out0, &root.join("frame-bare.png"));
    let (w, h) = img.dimensions();
    eprintln!("exported frame {w}x{h}: {}", root.join("frame.png").display());
    // Each text's box darkens the picture exactly where the shared layout puts it.
    let lp = kinora_media::LoadedProject::load(&dir).unwrap();
    for it in &p.texts {
        let (r, _, _) = lp.texts.place(it, w, h).unwrap();
        let (x, y) = ((r[0] + 5.0) as u32, (r[1] + r[3] / 2.0) as u32);
        let sum = |p: &image::Rgba<u8>| p[0] as i32 + p[1] as i32 + p[2] as i32;
        let (a, b) = (sum(img.get_pixel(x, y)), sum(img0.get_pixel(x, y)));
        eprintln!("text {} at {:?}: box edge {a} vs bare {b}", it.id, r);
        assert!(a + 60 < b || a < 120, "the text box should darken the picture");
        // just outside the box the picture is unchanged
        let (ox, oy) = ((r[0] - 6.0).max(0.0) as u32, y);
        if r[0] > 8.0 {
            assert!((sum(img.get_pixel(ox, oy)) - sum(img0.get_pixel(ox, oy))).abs() < 60);
        }
    }
    if std::env::var("KINORA_KEEP").is_err() {
        std::fs::remove_dir_all(&root).unwrap();
    }
}
