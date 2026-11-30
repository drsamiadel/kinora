//! cargo run -p kinora-capture --example record -- [seconds] [camera]
use kinora_capture::*;
use std::time::Duration;

fn main() -> anyhow::Result<()> {
    init_platform();
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(5);
    let use_cam = std::env::args().nth(2).is_some();
    let displays = list_displays();
    println!("displays: {displays:#?}");
    println!("mics: {:?}", audio::list_mics());
    let cams = camera::list_cameras();
    println!("cameras: {cams:?}");
    println!("windows: {}", list_windows().len());
    let camera = if use_cam { cams.first().and_then(|c| camera::CameraFeed::open(c).map_err(|e| println!("cam err {e}")).ok()) } else { None };
    let d = displays.iter().find(|d| d.primary).unwrap();
    let mut s = Session::start(SessionOptions {
        target: Target::Display(d.id),
        mic: Some(None),
        system_audio: true,
        camera,
        fps: 60,
        record_keys: true,
        record_clicks: true,
    })?;
    println!("warnings: {:?}", s.warnings);
    std::thread::sleep(Duration::from_secs(secs / 2));
    s.pause();
    std::thread::sleep(Duration::from_secs(1));
    s.resume();
    std::thread::sleep(Duration::from_secs(secs - secs / 2));
    println!("elapsed {:.2}", s.elapsed());
    let dir = s.stop()?;
    println!("DIR={}", dir.path.display());
    Ok(())
}
