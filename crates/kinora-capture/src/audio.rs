//! Microphone and system-audio (loopback) capture to 32-bit float WAV.

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{bounded, unbounded, Sender};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub enum AudioSource {
    /// None = system default microphone.
    Mic(Option<String>),
    /// Everything the default output device plays.
    System,
}

pub fn list_mics() -> Vec<String> {
    let host = cpal::default_host();
    host.input_devices().map(|it| it.map(|d| d.to_string()).collect()).unwrap_or_default()
}

pub fn default_mic() -> Option<String> {
    cpal::default_host().default_input_device().map(|d| d.to_string())
}

pub struct AudioCapture {
    stop: Sender<()>,
    thread: Option<JoinHandle<Result<()>>>,
    first: Arc<Mutex<Option<Instant>>>,
    level: Arc<Mutex<f32>>,
}

enum Msg {
    Data(Vec<f32>),
}

impl AudioCapture {
    pub fn start(source: AudioSource, path: PathBuf) -> Result<Self> {
        let (stop_tx, stop_rx) = bounded::<()>(1);
        let (ready_tx, ready_rx) = bounded::<Result<()>>(1);
        let first = Arc::new(Mutex::new(None));
        let level = Arc::new(Mutex::new(0.0f32));
        let (f2, l2) = (first.clone(), level.clone());
        let thread = std::thread::Builder::new().name("kinora-audio".into()).spawn(move || -> Result<()> {
            let host = cpal::default_host();
            let (device, config, keepalive_dev) = match &source {
                AudioSource::Mic(name) => {
                    let dev = match name {
                        Some(n) => host
                            .input_devices()?
                            .find(|d| &d.to_string() == n)
                            .or_else(|| host.default_input_device()),
                        None => host.default_input_device(),
                    };
                    let dev = match dev {
                        Some(d) => d,
                        None => {
                            let _ = ready_tx.send(Err(anyhow!("no microphone found")));
                            return Ok(());
                        }
                    };
                    let cfg = dev.default_input_config()?;
                    (dev, cfg, None)
                }
                AudioSource::System => {
                    let dev = match host.default_output_device() {
                        Some(d) => d,
                        None => {
                            let _ = ready_tx.send(Err(anyhow!("no output device")));
                            return Ok(());
                        }
                    };
                    let cfg = dev.default_output_config()?;
                    let ka = host.default_output_device();
                    (dev, cfg, ka)
                }
            };
            let channels = config.channels();
            let rate = config.sample_rate();
            let fmt = config.sample_format();
            let spec = hound::WavSpec { channels, sample_rate: rate, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
            let mut writer = hound::WavWriter::create(&path, spec).with_context(|| format!("creating {}", path.display()))?;
            let (tx, rx) = unbounded::<Msg>();

            let mk_cb = |tx: Sender<Msg>, first: Arc<Mutex<Option<Instant>>>, level: Arc<Mutex<f32>>| {
                move |data: Vec<f32>| {
                    {
                        let mut f = first.lock();
                        if f.is_none() {
                            *f = Some(Instant::now());
                        }
                    }
                    let peak = data.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                    *level.lock() = peak;
                    let _ = tx.send(Msg::Data(data));
                }
            };
            let cb = mk_cb(tx.clone(), f2.clone(), l2.clone());
            let err = |e| log::error!("audio stream error: {e}");
            let scfg: cpal::StreamConfig = config.config();
            let stream = match fmt {
                cpal::SampleFormat::F32 => device.build_input_stream::<f32, _, _>(scfg, move |d: &[f32], _| cb(d.to_vec()), err, None),
                cpal::SampleFormat::I16 => device.build_input_stream::<i16, _, _>(
                    scfg,
                    move |d: &[i16], _| cb(d.iter().map(|v| *v as f32 / 32768.0).collect()),
                    err,
                    None,
                ),
                cpal::SampleFormat::I32 => device.build_input_stream::<i32, _, _>(
                    scfg,
                    move |d: &[i32], _| cb(d.iter().map(|v| *v as f32 / 2147483648.0).collect()),
                    err,
                    None,
                ),
                cpal::SampleFormat::U16 => device.build_input_stream::<u16, _, _>(
                    scfg,
                    move |d: &[u16], _| cb(d.iter().map(|v| (*v as f32 - 32768.0) / 32768.0).collect()),
                    err,
                    None,
                ),
                other => {
                    let _ = ready_tx.send(Err(anyhow!("unsupported sample format {other:?}")));
                    return Ok(());
                }
            };
            let stream = match stream {
                Ok(s) => s,
                Err(e) => {
                    let _ = ready_tx.send(Err(anyhow!("audio stream: {e}")));
                    return Ok(());
                }
            };
            // Loopback only delivers packets while something plays: keep a silent stream alive.
            let keepalive = keepalive_dev.and_then(|d| {
                let c = d.default_output_config().ok()?;
                let ch = c.channels() as usize;
                let s = d
                    .build_output_stream::<f32, _, _>(
                        c.config(),
                        move |out: &mut [f32], _| out.iter_mut().for_each(|v| *v = 0.0),
                        |e| log::warn!("keepalive: {e}"),
                        None,
                    )
                    .ok()?;
                let _ = ch;
                s.play().ok()?;
                Some(s)
            });
            if let Err(e) = stream.play() {
                let _ = ready_tx.send(Err(anyhow!("audio play: {e}")));
                return Ok(());
            }
            let _ = ready_tx.send(Ok(()));
            drop(tx);
            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(Msg::Data(d)) => {
                        for s in d {
                            writer.write_sample(s)?;
                        }
                    }
                    Err(_) => {}
                }
            }
            drop(stream);
            drop(keepalive);
            while let Ok(Msg::Data(d)) = rx.try_recv() {
                for s in d {
                    writer.write_sample(s)?;
                }
            }
            writer.finalize()?;
            Ok(())
        })?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self { stop: stop_tx, thread: Some(thread), first, level }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(anyhow!("audio device did not start")),
        }
    }

    pub fn first_sample(&self) -> Option<Instant> {
        *self.first.lock()
    }

    pub fn level(&self) -> f32 {
        *self.level.lock()
    }

    pub fn stop(mut self) -> Result<()> {
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            t.join().map_err(|_| anyhow!("audio thread panicked"))??;
        }
        Ok(())
    }
}

/// Live microphone level meter (used by the launcher). Drop to stop.
pub struct MicMeter {
    inner: Option<AudioCapture>,
    _tmp: PathBuf,
}

impl MicMeter {
    pub fn start(name: Option<String>) -> Result<Self> {
        let tmp = std::env::temp_dir().join(format!("kinora-meter-{}.wav", std::process::id()));
        let inner = AudioCapture::start(AudioSource::Mic(name), tmp.clone())?;
        Ok(Self { inner: Some(inner), _tmp: tmp })
    }
    pub fn level(&self) -> f32 {
        self.inner.as_ref().map(|i| i.level()).unwrap_or(0.0)
    }
}

impl Drop for MicMeter {
    fn drop(&mut self) {
        if let Some(i) = self.inner.take() {
            let _ = i.stop();
        }
        let _ = std::fs::remove_file(&self._tmp);
    }
}
