//! The emulator window's audio output — `audioDrain()` → a ring → a cpal stream.
//!
//! Mirrors the SwiftUI `AudioOutput` idea: a producer thread pulls the runtime's
//! drained SID PCM (`pull_audio_drain`, mono i16 @ 44100) at ~the frame cadence and
//! pushes it into a lock-light ring; the cpal output callback only POPS from the ring
//! (never touches the State lock). Underrun = silence (no click). A small pre-roll
//! cushion absorbs jitter before playback starts.
//!
//! `pull_audio_drain`'s first call installs the SID capture hook + spawns the
//! runtime's persistent reSID render thread (constructed ONCE — the per-drain
//! reconstruct was the ~60 Hz hum, already fixed upstream). So this module just
//! drains + plays; it does not construct reSID.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};

use trx64_daemon::{pull_audio_drain, SharedState, AUDIO_SAMPLE_RATE};

use crate::audio_drc::{DrcConfig, Hermite, RateControl};

// Fork, P1 — the ring is now a lock-free SPSC queue (`rtrb`), the output is resampled
// 44 100 Hz → device rate by a cubic Hermite interpolator, and the buffer level is held
// at ~40 ms by DYNAMIC RATE CONTROL (±0.5% ratio nudges, see `audio_drc.rs`) instead of
// upstream's 200 ms pre-roll + drop-oldest governor. Same entry point, same drain thread.

/// Buffer level the rate control holds, in milliseconds of source audio.
const TARGET_MS: usize = 40;
/// Above this the backlog is stale (warp, a stall): drop down to the target at once.
const TRIM_MS: usize = 150;
/// Ring capacity: comfortably above `TRIM_MS` so a burst never blocks the producer.
const RING_MS: usize = 500;

/// Live audio-path figures for `/display` (all relaxed atomics, written by the callback).
#[derive(Default, Debug)]
pub struct AudioStats {
    /// Smoothed buffer level, source samples.
    pub fill: AtomicU32,
    /// Rate-control adjustment, parts per million (+ = consuming fast).
    pub adjust_ppm: AtomicI32,
    /// Output callbacks that ran dry after playback had started.
    pub underruns: AtomicU64,
    /// Samples dropped by the trim (backlog older than `TRIM_MS`).
    pub trimmed: AtomicU64,
    /// The device's output rate, Hz.
    pub out_rate: AtomicU32,
}

impl AudioStats {
    /// One line for the cockpit.
    pub fn summary(&self) -> String {
        let fill_ms = self.fill.load(Ordering::Relaxed) as f64 * 1000.0 / AUDIO_SAMPLE_RATE as f64;
        format!(
            "buffer {fill_ms:.1} ms (target {TARGET_MS}), rate {:+} ppm, {} Hz out, {} underruns, {} trimmed",
            self.adjust_ppm.load(Ordering::Relaxed),
            self.out_rate.load(Ordering::Relaxed),
            self.underruns.load(Ordering::Relaxed),
            self.trimmed.load(Ordering::Relaxed),
        )
    }
}

/// The output callback's state: the consumer end of the ring, the resampler, the rate
/// control. Owned by the callback alone — nothing here takes a lock.
struct Player {
    rx: rtrb::Consumer<i16>,
    resampler: Hermite,
    rate: RateControl,
    primed: bool,
    target: usize,
    trim: usize,
    stats: Arc<AudioStats>,
}

/// Owns the cpal stream + the producer thread; dropping it stops both.
pub struct AudioOutput {
    _stream: Stream,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
    stats: Arc<AudioStats>,
}

impl AudioOutput {
    /// Start audio for the given machine. Returns `None` (logging a warning) if no
    /// output device / supported config is available — the window still runs muted.
    pub fn start(state: SharedState) -> Option<Self> {
        let host = cpal::default_host();
        let device = match host.default_output_device() {
            Some(d) => d,
            None => {
                eprintln!("[trx64-cli] audio: no default output device — window runs muted.");
                return None;
            }
        };
        let supported = match device.default_output_config() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[trx64-cli] audio: no default output config ({e}) — muted.");
                return None;
            }
        };
        let sample_format = supported.sample_format();
        let channels = supported.config().channels.max(1) as usize;
        // The device's own rate: we resample, so there is no reason to ask for 44100 and
        // be refused (WASAPI shared mode only takes the mix format).
        let out_rate = supported.config().sample_rate.0;
        let config = StreamConfig {
            channels: supported.config().channels.max(1),
            sample_rate: cpal::SampleRate(out_rate),
            buffer_size: cpal::BufferSize::Default,
        };

        let src = AUDIO_SAMPLE_RATE as usize;
        let (tx, rx) = rtrb::RingBuffer::<i16>::new(src * RING_MS / 1000);
        let target = src * TARGET_MS / 1000;
        let stats = Arc::new(AudioStats::default());
        stats.out_rate.store(out_rate, Ordering::Relaxed);
        let player = Player {
            rx,
            resampler: Hermite::new(),
            rate: RateControl::new(
                AUDIO_SAMPLE_RATE as f64,
                out_rate as f64,
                DrcConfig { target: target as f64, max_adjust: 0.005, smoothing: 0.02, integral: 2e-6 },
            ),
            primed: false,
            target,
            trim: src * TRIM_MS / 1000,
            stats: Arc::clone(&stats),
        };

        let stream = build_stream(&device, &config, sample_format, channels, player)?;
        if let Err(e) = stream.play() {
            eprintln!("[trx64-cli] audio: stream.play failed ({e}) — muted.");
            return None;
        }

        // Producer thread: drain the runtime into the ring, a little more often than the
        // pacer finishes frames so a frame's samples arrive in one or two pieces.
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop);
        let join = thread::Builder::new()
            .name("trx64-cli-audio".into())
            .spawn(move || drain_loop(state, tx, stop_t))
            .ok();

        Some(AudioOutput { _stream: stream, stop, join, stats })
    }

    /// The live audio figures (for `/display`).
    pub fn stats(&self) -> Arc<AudioStats> {
        Arc::clone(&self.stats)
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        // _stream drops here → cpal stops the callback.
    }
}

/// Producer: pull drained PCM ~every 2 ms and push it into the ring. A full ring means
/// the callback is not consuming (device stalled): the newest samples are dropped.
fn drain_loop(state: SharedState, mut tx: rtrb::Producer<i16>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        let samples = pull_audio_drain(&state).samples;
        if !samples.is_empty() {
            let n = samples.len().min(tx.slots());
            if n > 0 {
                if let Ok(chunk) = tx.write_chunk_uninit(n) {
                    let _ = chunk.fill_from_iter(samples.into_iter().take(n));
                }
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn build_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    fmt: SampleFormat,
    channels: usize,
    mut player: Player,
) -> Option<Stream> {
    let err_fn = |e| eprintln!("[trx64-cli] audio stream error: {e}");
    let res = match fmt {
        SampleFormat::I16 => {
            device.build_output_stream(config, move |out: &mut [i16], _| fill(out, channels, &mut player), err_fn, None)
        }
        SampleFormat::F32 => {
            device.build_output_stream(config, move |out: &mut [f32], _| fill(out, channels, &mut player), err_fn, None)
        }
        SampleFormat::U16 => {
            device.build_output_stream(config, move |out: &mut [u16], _| fill(out, channels, &mut player), err_fn, None)
        }
        other => {
            eprintln!("[trx64-cli] audio: unsupported sample format {other:?} — muted.");
            return None;
        }
    };
    match res {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("[trx64-cli] audio: build_output_stream failed ({e}) — muted.");
            None
        }
    }
}

/// Fill an interleaved output buffer from the ring: resample mono 44 100 Hz to the
/// device rate at the rate-controlled step, up-mix to every channel. Underrun → silence.
fn fill<T: cpal::Sample + cpal::FromSample<f32>>(out: &mut [T], channels: usize, p: &mut Player) {
    let silence = T::from_sample(0.0f32);
    let available = p.rx.slots();
    // Pre-roll: hold silence until the cushion is met — at the start, and again after the
    // buffer ran dry (a pause, a stall). Going on from an empty buffer would crackle for
    // the seconds the rate control needs to fill it at ±0.5%.
    if !p.primed {
        if available >= p.target {
            p.primed = true;
            p.rate.reset();
        } else {
            out.fill(silence);
            return;
        }
    }
    // A stale backlog (warp, a stall): drop straight to the target.
    if available > p.trim {
        let drop = available - p.target;
        if let Ok(chunk) = p.rx.read_chunk(drop) {
            chunk.commit_all();
        }
        p.stats.trimmed.fetch_add(drop as u64, Ordering::Relaxed);
        p.rate.reset();
    }
    let step = p.rate.update(p.rx.slots());
    p.stats.fill.store(p.rate.fill() as u32, Ordering::Relaxed);
    p.stats.adjust_ppm.store((p.rate.adjust() * 1e6) as i32, Ordering::Relaxed);

    let channels = channels.max(1);
    let mut ran_dry = false;
    for frame in out.chunks_mut(channels) {
        let rx = &mut p.rx;
        let v = match p.resampler.next_sample(step, || rx.pop().ok().map(|s| s as f32 / 32768.0)) {
            Some(v) => T::from_sample(v.clamp(-1.0, 1.0)),
            None => {
                ran_dry = true;
                p.resampler.reset();
                silence
            }
        };
        frame.fill(v);
    }
    if ran_dry {
        p.stats.underruns.fetch_add(1, Ordering::Relaxed);
        p.primed = false;
    }
}
