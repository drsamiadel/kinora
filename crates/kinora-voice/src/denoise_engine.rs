//! Audio side of noise cancellation: a supervisor thread owning two WASAPI shared-mode streams
//! (cpal) — the physical mic (capture) and the virtual cable (render) — joined by a lock-free
//! SPSC ring.
//!
//! * **Capture callback** (cpal's WASAPI thread, raised to *above normal* on its first call):
//!   downmix → resample to 48 kHz → 480-sample frames → [`Processor`] → resample to the render
//!   rate → ring. No locks (one `try_read` when the mute state changed), no allocation.
//! * **Render callback** (same priority): ring → all channels. Keeps ~15 ms queued; clock drift
//!   between the two devices is absorbed by dropping surplus while the gate is closed (silence),
//!   underruns re-prime the queue.
//! * **Supervisor** (below normal, wakes every 50 ms): opens the devices, polls the source's
//!   endpoint mute, publishes meters / CPU / latency, and on device loss (stream error, or no
//!   capture callback for 1.5 s) drops the streams and retries every 2 s until the device is back.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, DeviceId, FromSample, HostId, Sample, SampleFormat, SizedSample, StreamConfig};
use kinora_shell_core::{settings, util};
use parking_lot::{Mutex, RwLock};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL};

use super::dsp::{self, Framer, Processor, Resampler, RATE};
use super::{keys, State};
use crate::com::{self, Device, Flow};

/// Queue kept between capture and render (ms).
const TARGET_MS: usize = 15;
/// Surplus dropped while silent above target + this (ms).
const DRIFT_MS: usize = 30;
/// Surplus dropped regardless above target + this (ms).
const HARD_MS: usize = 120;
/// Retry period while a device is missing.
const RETRY: Duration = Duration::from_secs(2);
/// No capture callback for this long = the device is gone.
const STALL: Duration = Duration::from_millis(1500);

// ---- engine handle -----------------------------------------------------------------------------

struct Handle {
    stop: Arc<AtomicBool>,
    restart: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

static ENGINE: Mutex<Option<Handle>> = Mutex::new(None);
static SOURCE: LazyLock<RwLock<Option<String>>> = LazyLock::new(|| RwLock::new(None));

pub(crate) fn running() -> bool {
    ENGINE.lock().is_some()
}

pub(crate) fn source_id() -> Option<String> {
    SOURCE.read().clone()
}

/// Start the supervisor (no-op if running).
pub(crate) fn start() {
    let mut g = ENGINE.lock();
    if g.is_some() {
        return;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let restart = Arc::new(AtomicBool::new(false));
    let (s, r) = (stop.clone(), restart.clone());
    super::set_status(|st| *st = super::Status { state: State::Starting, ..Default::default() });
    match std::thread::Builder::new().name("kinora-denoise".into()).spawn(move || supervise(s, r)) {
        Ok(thread) => *g = Some(Handle { stop, restart, thread }),
        Err(e) => {
            util::log(format!("denoise: cannot start thread: {e}"));
            super::set_status(|st| st.state = State::Off);
        }
    }
    crate::bump();
}

/// Stop and join (drops the streams, so the cable falls silent at once).
pub(crate) fn stop() {
    let h = ENGINE.lock().take();
    if let Some(h) = h {
        h.stop.store(true, Ordering::SeqCst);
        h.thread.thread().unpark();
        let _ = h.thread.join();
    }
    super::set_status(|st| *st = super::Status::default());
    crate::bump();
}

/// Re-open the devices (source / output setting changed).
pub(crate) fn restart() {
    if let Some(h) = ENGINE.lock().as_ref() {
        h.restart.store(true, Ordering::SeqCst);
        h.thread.thread().unpark();
    }
}

// ---- shared between callbacks and supervisor ---------------------------------------------------

fn f32_max(a: &AtomicU32, v: f32) {
    // Non-negative floats order like their bit patterns.
    a.fetch_max(v.max(0.0).to_bits(), Ordering::Relaxed);
}

fn take_f32(a: &AtomicU32) -> f32 {
    f32::from_bits(a.swap(0, Ordering::Relaxed))
}

/// Exponential moving average of a latency in microseconds.
fn ema_us(a: &AtomicU32, d: Duration) {
    let v = d.as_micros().min(1_000_000) as u32;
    let old = a.load(Ordering::Relaxed);
    a.store(if old == 0 { v } else { (old * 7 + v) / 8 }, Ordering::Relaxed);
}

#[derive(Default)]
struct Live {
    failed: AtomicBool,
    fail_msg: Mutex<String>,
    busy_ns: AtomicU64,
    in_callbacks: AtomicU64,
    in_peak: AtomicU32,
    out_peak: AtomicU32,
    vad: AtomicU32,
    voice: AtomicBool,
    /// The last processed block was silent (gate closed / muted): safe to drop samples.
    quiet: AtomicBool,
    muted_now: AtomicBool,
    endpoint_muted: AtomicBool,
    lat_in_us: AtomicU32,
    lat_frame_us: AtomicU32,
    lat_ring_us: AtomicU32,
    lat_out_us: AtomicU32,
    underruns: AtomicU32,
}

impl Live {
    fn fail(&self, msg: String) {
        if !self.failed.swap(true, Ordering::SeqCst) {
            *self.fail_msg.lock() = msg;
        }
    }
}

fn boost_thread() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
}

// ---- capture -----------------------------------------------------------------------------------

struct Capture {
    channels: usize,
    mono: Vec<f32>,
    up: Resampler,
    at48: Vec<f32>,
    framer: Framer,
    proc: Processor,
    down: Resampler,
    out: Vec<f32>,
    prod: rtrb::Producer<f32>,
    live: Arc<Live>,
    boosted: bool,
    seen_changes: u64,
    hotkey_muted: bool,
}

impl Capture {
    fn on_data<T>(&mut self, data: &[T], info: &cpal::InputCallbackInfo)
    where
        T: Sample,
        f32: FromSample<T>,
    {
        let t0 = Instant::now();
        if !self.boosted {
            boost_thread();
            self.boosted = true;
        }
        let live = &*self.live;
        live.in_callbacks.fetch_add(1, Ordering::Relaxed);

        // The mute hotkey's state (the voice module bumps `changes()` whenever it moves).
        let c = crate::changes();
        if c != self.seen_changes {
            if let Some(s) = crate::STATUS.try_read() {
                self.hotkey_muted = s.available && s.muted;
                self.seen_changes = c;
            }
        }
        let muted = self.hotkey_muted || live.endpoint_muted.load(Ordering::Relaxed);
        live.muted_now.store(muted, Ordering::Relaxed);
        let params = super::params();

        self.mono.clear();
        dsp::downmix(data, self.channels, &mut self.mono, |s| s.to_sample::<f32>());
        self.at48.clear();
        self.up.process(&self.mono, &mut self.at48);

        let Capture { framer, proc, down, out, at48, .. } = self;
        out.clear();
        let (mut in_pk, mut out_pk, mut vad, mut voice, mut open_any) = (0f32, 0f32, 0f32, false, false);
        framer.push(at48.as_slice(), |frame| {
            let fi = proc.process(frame, &params, muted);
            in_pk = in_pk.max(fi.in_peak);
            out_pk = out_pk.max(fi.out_peak);
            vad = vad.max(fi.vad);
            voice |= fi.open && fi.vad >= dsp::VAD_VOICE;
            open_any |= fi.open && fi.out_peak > 1e-4;
            down.process(frame, out);
        });
        // A full ring means the render side stalled: the rest is dropped.
        let _ = self.prod.push_partial_slice(&self.out);

        f32_max(&live.in_peak, in_pk);
        f32_max(&live.out_peak, out_pk);
        f32_max(&live.vad, vad);
        if voice {
            live.voice.store(true, Ordering::Relaxed);
        }
        if !self.out.is_empty() {
            live.quiet.store(!open_any, Ordering::Relaxed);
        }
        let ts = info.timestamp();
        ema_us(&live.lat_in_us, ts.callback.saturating_duration_since(ts.capture));
        ema_us(&live.lat_frame_us, Duration::from_micros(self.framer.pending() as u64 * 1_000_000 / RATE as u64));
        live.busy_ns.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

// ---- render ------------------------------------------------------------------------------------

struct Playback {
    channels: usize,
    rate: usize,
    cons: rtrb::Consumer<f32>,
    priming: bool,
    live: Arc<Live>,
    boosted: bool,
}

impl Playback {
    fn on_data(&mut self, data: &mut [f32], info: &cpal::OutputCallbackInfo) {
        let t0 = Instant::now();
        if !self.boosted {
            boost_thread();
            self.boosted = true;
        }
        let live = &*self.live;
        let ch = self.channels.max(1);
        let frames = data.len() / ch;
        let target = self.rate * TARGET_MS / 1000;
        let mut avail = self.cons.slots();
        if self.priming {
            if avail < target + frames {
                data.fill(0.0);
                ema_us(&live.lat_ring_us, Duration::from_micros((target * 1_000_000 / self.rate.max(1)) as u64));
                return;
            }
            self.priming = false;
        }
        // Clock drift: too much queued → drop the surplus, inaudibly while silent.
        let keep = target + frames;
        let high = keep + self.rate * DRIFT_MS / 1000;
        let hard = keep + self.rate * HARD_MS / 1000;
        if avail > hard || (avail > high && live.quiet.load(Ordering::Relaxed)) {
            if let Ok(chunk) = self.cons.read_chunk(avail - keep) {
                chunk.commit_all();
                avail = keep;
            }
        }
        if avail < frames {
            live.underruns.fetch_add(1, Ordering::Relaxed);
            self.priming = true;
        }
        for f in data.chunks_exact_mut(ch) {
            let s = self.cons.pop().unwrap_or(0.0);
            f.fill(s);
        }
        let ts = info.timestamp();
        ema_us(&live.lat_out_us, ts.playback.saturating_duration_since(ts.callback));
        ema_us(&live.lat_ring_us, Duration::from_micros((self.cons.slots() * 1_000_000 / self.rate.max(1)) as u64));
        live.busy_ns.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

// ---- opening -----------------------------------------------------------------------------------

struct Running {
    // Field order = drop order: stop capture before render.
    _input: cpal::Stream,
    _output: cpal::Stream,
    live: Arc<Live>,
    source: Device,
    source_vol: Option<IAudioEndpointVolume>,
}

/// Pick the source mic and the output endpoint from the settings.
fn resolve() -> Result<(Device, Device), (State, &'static str)> {
    let outs = com::devices(Flow::Output);
    let want_out = settings::get_str(keys::OUTPUT, "");
    let out = outs.iter().find(|d| !want_out.is_empty() && d.id == want_out).cloned().or_else(|| {
        let names: Vec<&str> = outs.iter().map(|d| d.name.as_str()).collect();
        super::find_cable_input(&names).map(|i| outs[i].clone())
    });
    let Some(out) = out else { return Err((State::NoCable, "VB-CABLE is not installed")) };

    let ins = com::devices(Flow::Input);
    let want_in = settings::get_str(keys::SOURCE, "");
    let mic = if want_in.is_empty() {
        ins.iter().find(|d| d.default && !super::is_virtual(&d.name)).or_else(|| ins.iter().find(|d| !super::is_virtual(&d.name))).cloned()
    } else {
        ins.iter().find(|d| d.id == want_in).cloned()
    };
    let Some(mic) = mic else {
        return Err(if want_in.is_empty() { (State::NoMic, "No microphone found") } else { (State::Waiting, "Waiting for the microphone") });
    };
    // Never feed the cable into itself.
    let in_names = [mic.name.as_str()];
    if super::find_cable_output(&out.name, &in_names).is_some() {
        return Err((State::NoMic, "The microphone is the cable itself"));
    }
    Ok((mic, out))
}

fn wasapi_device(host: &cpal::Host, id: &str) -> Option<cpal::Device> {
    host.device_by_id(&DeviceId::new(HostId::Wasapi, id))
}

fn open(mic: &Device, out: &Device) -> Result<Running, String> {
    let host = cpal::default_host();
    let idev = wasapi_device(&host, &mic.id).ok_or("microphone not found")?;
    let odev = wasapi_device(&host, &out.id).ok_or("output device not found")?;
    let icfg = idev.default_input_config().map_err(|e| format!("microphone format: {e}"))?;
    let ocfg = odev.default_output_config().map_err(|e| format!("output format: {e}"))?;
    let live = Arc::new(Live::default());

    // Render first (its rate decides the capture side's output resampler). Shared mode with
    // automatic conversion accepts 48 kHz float on any endpoint; fall back to its own rate.
    let mut built = None;
    let mut last_err = String::new();
    for rate in [RATE, ocfg.sample_rate()] {
        let (prod, cons) = rtrb::RingBuffer::<f32>::new(rate as usize / 2);
        let cfg = StreamConfig { channels: ocfg.channels(), sample_rate: rate, buffer_size: BufferSize::Fixed(rate / 100) };
        let mut pb = Playback { channels: ocfg.channels() as usize, rate: rate as usize, cons, priming: true, live: live.clone(), boosted: false };
        let l = live.clone();
        match odev.build_output_stream::<f32, _, _>(cfg, move |d, i| pb.on_data(d, i), move |e| on_error(&l, e, "output"), None) {
            Ok(s) => {
                built = Some((s, prod, rate));
                break;
            }
            Err(e) => last_err = format!("output stream: {e}"),
        }
    }
    let (output, prod, out_rate) = built.ok_or(last_err)?;

    let in_rate = icfg.sample_rate();
    let cap = Capture {
        channels: icfg.channels().max(1) as usize,
        mono: Vec::with_capacity(in_rate as usize),
        up: Resampler::new(in_rate, RATE),
        at48: Vec::with_capacity(RATE as usize),
        framer: Framer::default(),
        proc: Processor::new(),
        down: Resampler::new(RATE, out_rate),
        out: Vec::with_capacity(out_rate as usize),
        prod,
        live: live.clone(),
        boosted: false,
        seen_changes: 0,
        hotkey_muted: false,
    };
    let cfg = StreamConfig { channels: icfg.channels(), sample_rate: in_rate, buffer_size: BufferSize::Fixed((in_rate / 100).max(1)) };
    let input = match icfg.sample_format() {
        SampleFormat::F32 => build_input::<f32>(&idev, cfg, cap, &live),
        SampleFormat::I16 => build_input::<i16>(&idev, cfg, cap, &live),
        SampleFormat::I32 => build_input::<i32>(&idev, cfg, cap, &live),
        SampleFormat::U8 => build_input::<u8>(&idev, cfg, cap, &live),
        f => return Err(format!("unsupported microphone format {f:?}")),
    }
    .map_err(|e| format!("microphone stream: {e}"))?;

    output.play().map_err(|e| format!("output start: {e}"))?;
    input.play().map_err(|e| format!("microphone start: {e}"))?;

    let source_vol = com::enumerator().and_then(|en| com::device_by_id(&en, &mic.id)).and_then(|d| com::endpoint_volume(&d));
    super::set_status(|s| {
        s.mic = mic.name.clone();
        s.output = out.name.clone();
        s.mic_rate = in_rate;
    });
    Ok(Running { _input: input, _output: output, live, source: mic.clone(), source_vol })
}

fn build_input<T>(dev: &cpal::Device, cfg: StreamConfig, mut cap: Capture, live: &Arc<Live>) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let l = live.clone();
    dev.build_input_stream::<T, _, _>(cfg, move |d: &[T], i| cap.on_data(d, i), move |e| on_error(&l, e, "microphone"), None)
}

fn on_error(live: &Live, e: cpal::Error, what: &str) {
    if e.kind() == cpal::ErrorKind::DeviceChanged {
        return;
    }
    live.fail(format!("{what}: {e}"));
}

// ---- supervisor --------------------------------------------------------------------------------

fn supervise(stop: Arc<AtomicBool>, restart: Arc<AtomicBool>) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    com::ensure_com();
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f32;
    let mut run: Option<Running> = None;
    let mut next_try = Instant::now();
    let mut last_logged = String::new();
    let mut last_stats = Instant::now();
    let mut last_busy = 0u64;
    let mut last_callbacks = 0u64;
    let mut last_callback_at = Instant::now();
    let mut last_default_check = Instant::now();

    while !stop.load(Ordering::SeqCst) {
        if restart.swap(false, Ordering::SeqCst) {
            run = None; // field order stops the capture before the render stream
            next_try = Instant::now();
        }

        // Lost a device? (stream error, or the capture stopped calling us)
        if let Some(r) = &run {
            let n = r.live.in_callbacks.load(Ordering::Relaxed);
            if n != last_callbacks {
                last_callbacks = n;
                last_callback_at = Instant::now();
            }
            let stalled = last_callback_at.elapsed() > STALL;
            if r.live.failed.load(Ordering::SeqCst) || stalled {
                let why = if stalled { "the microphone stopped sending audio".to_owned() } else { r.live.fail_msg.lock().clone() };
                util::log(format!("denoise: stream lost ({why}); waiting for the device"));
                run = None;
                *SOURCE.write() = None;
                super::on_source_gone();
                super::toast("Paused: an audio device was disconnected");
                super::set_status(|s| {
                    s.state = State::Waiting;
                    s.detail = why;
                    s.in_db = dsp::FLOOR_DB;
                    s.out_db = dsp::FLOOR_DB;
                    s.voice = false;
                });
                next_try = Instant::now() + RETRY;
            }
        }

        // (Re)open.
        if run.is_none() && Instant::now() >= next_try {
            match resolve() {
                Err((state, why)) => {
                    if why != last_logged {
                        util::log(format!("denoise: {why}"));
                        last_logged = why.to_owned();
                    }
                    super::set_status(|s| {
                        s.state = state;
                        s.detail = why.to_owned();
                    });
                    next_try = Instant::now() + RETRY;
                }
                Ok((mic, out)) => match open(&mic, &out) {
                    Ok(r) => {
                        last_logged.clear();
                        last_callbacks = 0;
                        last_callback_at = Instant::now();
                        last_busy = 0;
                        last_stats = Instant::now();
                        *SOURCE.write() = Some(r.source.id.clone());
                        util::log(format!("denoise: running ({} → {})", mic.name, out.name));
                        super::set_status(|s| {
                            s.state = State::Running;
                            s.detail.clear();
                            s.underruns = 0;
                        });
                        super::on_running();
                        run = Some(r);
                    }
                    Err(e) => {
                        if e != last_logged {
                            util::log(format!("denoise: {e}"));
                            last_logged = e.clone();
                        }
                        super::set_status(|s| {
                            s.state = State::Failed;
                            s.detail = e;
                        });
                        next_try = Instant::now() + RETRY;
                    }
                },
            }
            crate::bump();
        }

        if let Some(r) = &run {
            // Endpoint mute of the physical mic (the hotkey state is read by the callback itself).
            if let Some(v) = &r.source_vol {
                r.live.endpoint_muted.store(com::get_mute(v).unwrap_or(false), Ordering::Relaxed);
            }
            // Follow the default microphone when no specific one is chosen.
            if last_default_check.elapsed() >= RETRY {
                last_default_check = Instant::now();
                if settings::get_str(keys::SOURCE, "").is_empty() {
                    let def = com::devices(Flow::Input).into_iter().find(|d| d.default && !super::is_virtual(&d.name));
                    if def.is_some_and(|d| d.id != r.source.id) {
                        restart.store(true, Ordering::SeqCst);
                    }
                }
            }
            // Meters / CPU / latency, 4× a second.
            let dt = last_stats.elapsed();
            if dt >= Duration::from_millis(250) {
                last_stats = Instant::now();
                let l = &r.live;
                let busy = l.busy_ns.load(Ordering::Relaxed);
                let core = (busy - last_busy) as f32 / dt.as_nanos().max(1) as f32 * 100.0;
                last_busy = busy;
                let us = |a: &AtomicU32| a.load(Ordering::Relaxed) as f32 / 1000.0;
                let algo_ms = Processor::DELAY as f32 * 1000.0 / RATE as f32;
                let latency = us(&l.lat_in_us) + us(&l.lat_frame_us) + algo_ms + us(&l.lat_ring_us) + us(&l.lat_out_us);
                let (inp, outp, vad) = (take_f32(&l.in_peak), take_f32(&l.out_peak), take_f32(&l.vad));
                let voice = l.voice.swap(false, Ordering::Relaxed);
                super::set_status(|s| {
                    s.in_db = dsp::to_db(inp);
                    s.out_db = dsp::to_db(outp);
                    s.vad = vad;
                    s.voice = voice;
                    s.muted = l.muted_now.load(Ordering::Relaxed);
                    s.cpu_core = core;
                    s.cpu = core / cores;
                    s.latency_ms = latency;
                    s.underruns = l.underruns.load(Ordering::Relaxed);
                });
            }
        }
        std::thread::park_timeout(Duration::from_millis(50));
    }
    drop(run);
    *SOURCE.write() = None;
    super::on_source_gone();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::denoise::dsp::FRAME;

    #[test]
    fn atomic_peak_hold() {
        let a = AtomicU32::new(0);
        f32_max(&a, 0.25);
        f32_max(&a, 0.5);
        f32_max(&a, 0.1);
        f32_max(&a, -3.0);
        assert_eq!(take_f32(&a), 0.5);
        assert_eq!(take_f32(&a), 0.0);
    }

    #[test]
    fn latency_average() {
        let a = AtomicU32::new(0);
        ema_us(&a, Duration::from_millis(10));
        assert_eq!(a.load(Ordering::Relaxed), 10_000);
        for _ in 0..100 {
            ema_us(&a, Duration::from_millis(20));
        }
        assert!((19_900..=20_000).contains(&a.load(Ordering::Relaxed)));
    }

    #[test]
    fn queue_sizes_fit_the_ring() {
        // The ring (½ s) must hold the hard limit plus a render period at any rate.
        for rate in [44_100usize, 48_000, 96_000] {
            let keep = rate * TARGET_MS / 1000 + rate / 100;
            assert!(keep + rate * HARD_MS / 1000 < rate / 2);
        }
        assert_eq!(FRAME, 480);
    }
}
