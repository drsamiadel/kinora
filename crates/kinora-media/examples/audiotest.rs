//! Exercise the audio pipeline: cargo run -p kinora-media --example audiotest -- <audio or video file> <out dir>
use kinora_project::*;
use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    let src = PathBuf::from(std::env::args().nth(1).expect("source file"));
    let out = PathBuf::from(std::env::args().nth(2).expect("out dir"));
    std::fs::create_dir_all(&out)?;
    let t0 = std::time::Instant::now();
    let dir = kinora_media::audio_studio::import_file(&src)?;
    println!("imported into {} in {:.1}s", dir.path.display(), t0.elapsed().as_secs_f64());
    let meta = dir.read_audio_meta()?;
    let mut p = dir.audio_project_or_default()?;
    println!("duration {:.2}s, clips {}", meta.duration, p.clips.len());

    // every voice preset, character, reverb, eq, pitch, loudness
    let mut cases: Vec<(String, VoiceFx)> = vec![];
    for vp in VoicePreset::ALL {
        cases.push((format!("preset-{}", vp.label()), vp.fx()));
    }
    for c in Character::ALL {
        cases.push((format!("char-{}", c.label()), VoiceFx { character: c, ..Default::default() }));
    }
    for r in Reverb::ALL {
        cases.push((format!("rev-{}", r.label()), VoiceFx { reverb: r, reverb_mix: 0.6, ..Default::default() }));
    }
    for q in EqPreset::ALL {
        cases.push((format!("eq-{}", q.label()), VoiceFx { eq: q, bands: [3.0; 10], ..Default::default() }));
    }
    for l in Loudness::ALL {
        cases.push((format!("loud-{}", l.label()), VoiceFx { loudness: l, ..Default::default() }));
    }
    cases.push(("everything".into(), VoiceFx {
        enhance: true, noise: 0.9, rumble: true, deess: true, compress: 1.0, eq: EqPreset::Podcast, pitch: -4.0,
        reverb: Reverb::Hall, reverb_mix: 0.5, echo: 0.6, character: Character::Radio, gain_db: 6.0, balance: -0.5,
        width: 2.0, fade_in: 1.0, fade_out: 1.0, loudness: Loudness::Podcast, bands: [0.0; 10],
    }));
    let mut failed = 0;
    for (name, fx) in &cases {
        p.fx = *fx;
        let t = std::time::Instant::now();
        match kinora_media::audio_studio::render_output(&dir, &meta, &p, true) {
            Some(s) if !s.is_empty() => {
                let peak = s.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                let secs = s.len() as f64 / 2.0 / 48000.0;
                let ok = (secs - output_duration(&p.clips)).abs() < 0.5 && peak > 0.001 && peak.is_finite();
                if !ok {
                    failed += 1;
                }
                println!("{:<26} {:>6.2}s out, peak {:.3}, {:.2}s  {}", name, secs, peak, t.elapsed().as_secs_f64(), if ok { "ok" } else { "BAD" });
            }
            _ => {
                failed += 1;
                println!("{name:<26} FAILED (graph: {})", fx.source_chain(48000));
            }
        }
    }

    // edits: split + speed + remove range
    p.fx = VoicePreset::Studio.fx();
    let d = output_duration(&p.clips);
    remove_range(&mut p.clips, d * 0.2, d * 0.3);
    split_at(&mut p.clips, d * 0.5);
    if let Some(c) = p.clips.last_mut() {
        c.speed = 1.5;
    }
    p.markers.push(Marker { id: 1, t: 1.0, label: "x".into() });
    for f in AudioFormat::ALL {
        p.export.format = f;
        p.export.title = "Kinora test".into();
        let o = out.join(format!("export.{}", f.ext()));
        let t = std::time::Instant::now();
        match kinora_media::audio_studio::export_audio(&dir, &meta, &p, &o) {
            Ok(_) => println!("export {:<5} {:>8} bytes in {:.2}s", f.label(), std::fs::metadata(&o)?.len(), t.elapsed().as_secs_f64()),
            Err(e) => {
                failed += 1;
                println!("export {} FAILED: {e:#}", f.label())
            }
        }
    }
    // silence detection
    let mono = kinora_media::audio_studio::decode_main_mono(&dir, meta.mic.as_ref().unwrap(), 16000, meta.duration).unwrap();
    let sc = kinora_media::audio_studio::speech_clips(&mono, 16000, &dir.audio_project_or_default()?.clips, 0.5);
    println!("speech clips: {} ({:.1}s of {:.1}s)", sc.len(), output_duration(&sc), meta.duration);
    std::fs::remove_dir_all(&dir.path)?;
    println!("failures: {failed}");
    Ok(())
}
