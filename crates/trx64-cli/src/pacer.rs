//! Frame pacing for the GPU window (fork, P1).
//!
//! While the GPU window is open, this thread — not the 5 ms wall-clock pump in `main.rs`
//! — advances the machine, ONE WHOLE EMULATED FRAME per step (`session/tick
//! { untilPublish: true }`), hands the finished picture to the window, and waits for the
//! next frame's moment. Every emulated frame is therefore presented exactly once, at the
//! model's true rate (PAL 985 248 / 19 656 = 50.1246 Hz, NTSC 1 022 730 / 17 095 =
//! 59.826 Hz) instead of being sampled by an unrelated 20 ms timer.
//!
//! What "the next frame's moment" is depends on the [`PaceMode`]:
//!
//! - `Vrr` / `Timer`: an absolute deadline schedule, `t0 + n·period`, so rounding never
//!   accumulates into drift. On Windows the wait is a high-resolution waitable timer plus
//!   a short spin, on a thread registered with MMCSS ("Games"). The window presents with
//!   tearing allowed (VRR) or mailbox (timer).
//! - `Vsync`: the display is the clock. The next frame is emulated when the window says
//!   its last present went through (`Fifo` blocks until vblank).
//!
//! The handoff never blocks either side for long: the pacer fills its own buffer, then
//! swaps it into the shared slot under a mutex held for a pointer swap.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::engine::Engine;

/// Who sets the pace (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaceMode {
    Vrr,
    Vsync,
    Timer,
}

impl PaceMode {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "vrr" | "gsync" | "freesync" => PaceMode::Vrr,
            "vsync" => PaceMode::Vsync,
            "timer" | "mailbox" => PaceMode::Timer,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            PaceMode::Vrr => "vrr",
            PaceMode::Vsync => "vsync",
            PaceMode::Timer => "timer",
        }
    }
    fn to_u8(self) -> u8 {
        self as u8
    }
    fn from_u8(v: u8) -> Self {
        match v {
            1 => PaceMode::Vsync,
            2 => PaceMode::Timer,
            _ => PaceMode::Vrr,
        }
    }
}

/// One finished picture: palette indices of the model's canvas.
#[derive(Clone, Default)]
pub struct Frame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub indices: Vec<u8>,
}

// ── drift-free deadlines ─────────────────────────────────────────────────────

/// `t0 + n·period`, re-anchored when the period changes or the schedule falls behind.
#[derive(Clone, Copy, Debug)]
pub struct Deadlines {
    t0: Instant,
    n: u64,
    period: Duration,
}

impl Deadlines {
    pub fn new(now: Instant, period: Duration) -> Self {
        Self { t0: now, n: 0, period }
    }

    /// The deadline for the next frame. `now` is when the caller is ready to wait.
    ///
    /// A changed period (model switch) re-anchors at the last deadline, so the switch
    /// does not jump. Falling more than two periods behind (a stall, a breakpoint, the
    /// debugger) re-anchors at `now` instead of racing to catch up.
    pub fn next(&mut self, now: Instant, period: Duration) -> Instant {
        if period != self.period {
            self.t0 = self.at(self.n);
            self.n = 0;
            self.period = period;
        }
        self.n += 1;
        let d = self.at(self.n);
        if now > d + self.period * 2 {
            self.t0 = now;
            self.n = 0;
            return now;
        }
        d
    }

    fn at(&self, n: u64) -> Instant {
        // Duration × u32 would overflow after ~4e9 frames; nanos in u128 never will.
        let ns = self.period.as_nanos() * n as u128;
        self.t0 + Duration::from_nanos(ns as u64)
    }
}

/// Is a display refreshing at `mhz` close enough to `period` (within 1%) to be the
/// emulation's clock? Unknown (0) counts as no.
pub fn display_matches(mhz: u32, period: Duration) -> bool {
    if mhz == 0 {
        return false;
    }
    let display_hz = mhz as f64 / 1000.0;
    let model_hz = 1.0 / period.as_secs_f64();
    ((display_hz - model_hz) / model_hz).abs() <= 0.01
}

/// The exact frame period of a model's timing.
pub fn frame_period(frame_rate: f64) -> Duration {
    if frame_rate.is_finite() && frame_rate > 1.0 {
        Duration::from_secs_f64(1.0 / frame_rate)
    } else {
        Duration::from_millis(20)
    }
}

// ── interval statistics (for /video) ─────────────────────────────────────────

/// The last N intervals between events: mean and spread.
#[derive(Clone, Debug)]
pub struct Intervals {
    last: Option<Instant>,
    ring: Vec<f64>,
    pos: usize,
    filled: bool,
}

impl Intervals {
    pub fn new(n: usize) -> Self {
        Self { last: None, ring: vec![0.0; n.max(2)], pos: 0, filled: false }
    }
    pub fn mark(&mut self, at: Instant) {
        if let Some(prev) = self.last {
            let ms = at.duration_since(prev).as_secs_f64() * 1000.0;
            self.ring[self.pos] = ms;
            self.pos = (self.pos + 1) % self.ring.len();
            if self.pos == 0 {
                self.filled = true;
            }
        }
        self.last = Some(at);
    }
    pub fn reset(&mut self) {
        self.last = None;
        self.pos = 0;
        self.filled = false;
    }
    /// (mean ms, standard deviation ms, samples) — `None` before two marks.
    pub fn summary(&self) -> Option<(f64, f64, usize)> {
        let n = if self.filled { self.ring.len() } else { self.pos };
        if n == 0 {
            return None;
        }
        let xs = &self.ring[..n];
        let mean = xs.iter().sum::<f64>() / n as f64;
        let var = xs.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / n as f64;
        Some((mean, var.sqrt(), n))
    }
}

// ── the shared state between the pacer thread and the window ─────────────────

struct Shared {
    mode: AtomicU8,
    stop: AtomicBool,
    /// The newest finished picture, and whether the window has taken it yet.
    latest: Mutex<(Frame, bool)>,
    /// Count of presents the window reported, for `Vsync` mode.
    presents: Mutex<u64>,
    presented_cv: Condvar,
    /// The window's last answer was "could not present" (minimised, occluded, surface
    /// lost): no vblank paced it, so `Vsync` keeps time by the timer for that frame.
    present_failed: AtomicBool,
    /// A `FrameReady` notification is in flight (so the window's event queue holds at
    /// most one, however fast warp produces frames).
    notify_pending: AtomicBool,
    emu_intervals: Mutex<Intervals>,
    present_intervals: Mutex<Intervals>,
    /// Pictures overwritten before the window took them (= emulated but never shown).
    replaced: std::sync::atomic::AtomicU64,
    /// The window's monitor refresh rate in mHz (0 = unknown), for `Vsync` mode.
    display_mhz: std::sync::atomic::AtomicU32,
    /// `Vsync` was asked for but the display is too far from the C64 rate to be the clock.
    vsync_by_timer: AtomicBool,
}

/// The pacer thread. Dropping it stops the thread and hands the machine back to the
/// wall-clock pump.
pub struct Pacer {
    shared: Arc<Shared>,
    engine: Engine,
    join: Option<thread::JoinHandle<()>>,
}

impl Pacer {
    /// Start pacing `engine`'s machine. `notify` is called (from the pacer thread) when a
    /// new picture is ready; it should wake the window — at most one call is outstanding
    /// until the window calls [`Pacer::take_frame`].
    pub fn start(engine: Engine, mode: PaceMode, notify: impl Fn() + Send + 'static) -> Self {
        let shared = Arc::new(Shared {
            mode: AtomicU8::new(mode.to_u8()),
            stop: AtomicBool::new(false),
            latest: Mutex::new((Frame::default(), false)),
            presents: Mutex::new(0),
            presented_cv: Condvar::new(),
            present_failed: AtomicBool::new(false),
            notify_pending: AtomicBool::new(false),
            emu_intervals: Mutex::new(Intervals::new(250)),
            present_intervals: Mutex::new(Intervals::new(250)),
            replaced: std::sync::atomic::AtomicU64::new(0),
            display_mhz: std::sync::atomic::AtomicU32::new(0),
            vsync_by_timer: AtomicBool::new(false),
        });
        engine.set_frame_paced(true);
        let sh = Arc::clone(&shared);
        let eng = engine.clone();
        let join = thread::Builder::new()
            .name("trx64-cli-pacer".into())
            .spawn(move || run(eng, sh, notify))
            .ok();
        if join.is_none() {
            engine.set_frame_paced(false); // no thread: let the wall-clock pump carry on
        }
        Pacer { shared, engine, join }
    }

    pub fn mode(&self) -> PaceMode {
        PaceMode::from_u8(self.shared.mode.load(Ordering::SeqCst))
    }

    pub fn set_mode(&self, mode: PaceMode) {
        self.shared.mode.store(mode.to_u8(), Ordering::SeqCst);
        self.shared.presented_cv.notify_all();
    }

    /// Swap the newest unseen picture into `into`. `false` when there is none.
    pub fn take_frame(&self, into: &mut Frame) -> bool {
        self.shared.notify_pending.store(false, Ordering::SeqCst);
        let mut slot = self.shared.latest.lock().unwrap();
        if !slot.1 {
            return false;
        }
        std::mem::swap(&mut slot.0, into);
        slot.1 = false;
        true
    }

    /// The window presented a frame (drives `Vsync` mode, and the statistics).
    pub fn presented(&self, at: Instant) {
        self.shared.present_intervals.lock().unwrap().mark(at);
        self.shared.present_failed.store(false, Ordering::SeqCst);
        *self.shared.presents.lock().unwrap() += 1;
        self.shared.presented_cv.notify_all();
    }

    /// The window could not present the pacer's frame (minimised, occluded, surface
    /// lost). In `Vsync` the pacer then paces that frame by its timer instead of waiting
    /// for a vblank that is not coming.
    pub fn present_failed(&self) {
        self.shared.present_failed.store(true, Ordering::SeqCst);
        *self.shared.presents.lock().unwrap() += 1;
        self.shared.presented_cv.notify_all();
    }

    /// The refresh rate of the monitor the window is on (mHz, 0 = unknown).
    pub fn set_display_mhz(&self, mhz: u32) {
        self.shared.display_mhz.store(mhz, Ordering::Relaxed);
    }

    /// `Vsync` was asked for, but the display's refresh is too far from the C64's rate
    /// to drive emulation (it would run the machine at the display's speed), so the
    /// exact-rate timer paces instead while the window still presents on vblank.
    pub fn vsync_by_timer(&self) -> bool {
        self.shared.vsync_by_timer.load(Ordering::Relaxed)
    }

    /// Pictures the pacer produced that the window never presented.
    pub fn replaced(&self) -> u64 {
        self.shared.replaced.load(Ordering::Relaxed)
    }

    /// (emulated-frame interval, presented-frame interval) as (mean ms, sd ms, samples).
    pub fn stats(&self) -> (Option<(f64, f64, usize)>, Option<(f64, f64, usize)>) {
        (
            self.shared.emu_intervals.lock().unwrap().summary(),
            self.shared.present_intervals.lock().unwrap().summary(),
        )
    }
}

impl Drop for Pacer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.presented_cv.notify_all();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        self.engine.set_frame_paced(false);
    }
}

/// How long emulating one frame has recently taken: the largest of the last N, so the
/// pacer can start that early and still have the frame ready at its deadline.
struct EmuCost {
    ring: [Duration; 60],
    pos: usize,
}

impl EmuCost {
    fn new() -> Self {
        Self { ring: [Duration::from_millis(4); 60], pos: 0 }
    }
    fn record(&mut self, d: Duration) {
        self.ring[self.pos] = d;
        self.pos = (self.pos + 1) % self.ring.len();
    }
    /// How far ahead of the deadline to start emulating: the recent worst case plus a
    /// millisecond, but never most of a frame (then we are simply behind).
    fn lead(&self, period: Duration) -> Duration {
        let worst = self.ring.iter().copied().max().unwrap_or_default();
        (worst + Duration::from_millis(1)).min(period * 3 / 4)
    }
}

fn run(engine: Engine, sh: Arc<Shared>, notify: impl Fn()) {
    let _mmcss = sys::GameThread::enter();
    let mut sleeper = sys::PreciseSleeper::new();
    let state = engine.shared_state().clone();

    let mut scratch = Frame::default();
    let mut last_seq: Option<u64> = None;
    let mut period = frame_period(trx64_daemon::machine_model(&state).timing.frame_rate);
    let mut deadlines = Deadlines::new(Instant::now(), period);
    let mut last_mode = PaceMode::from_u8(sh.mode.load(Ordering::SeqCst));
    let mut cost = EmuCost::new();
    // Warp is read from the daemon, but not every frame (it is a JSON round trip).
    let mut warp = engine.is_warp();
    let mut warp_check = 0u32;

    // Emulate one frame; if it produced a new picture, copy it into `scratch`.
    // Returns (tick, new picture?).
    let emulate = |scratch: &mut Frame, last_seq: &mut Option<u64>| {
        let tick = engine.pump_to_publish();
        // A rewind restores an older machine, so "changed", not "grew".
        let new_picture = *last_seq != Some(tick.publish_seq);
        if new_picture {
            let meta = trx64_daemon::pull_frame_into(&state, &mut scratch.indices);
            scratch.seq = meta.seq;
            scratch.width = meta.width;
            scratch.height = meta.height;
            *last_seq = Some(meta.seq);
        }
        (tick, new_picture)
    };
    // Hand `scratch` to the window and wake it.
    let handoff = |scratch: &mut Frame| {
        {
            let mut slot = sh.latest.lock().unwrap();
            if slot.1 {
                // The window never took the previous picture: it is replaced, not shown.
                sh.replaced.fetch_add(1, Ordering::Relaxed);
            }
            std::mem::swap(&mut slot.0, scratch);
            slot.1 = true;
        }
        sh.emu_intervals.lock().unwrap().mark(Instant::now());
        if !sh.notify_pending.swap(true, Ordering::SeqCst) {
            notify();
        }
    };

    while !sh.stop.load(Ordering::SeqCst) && !engine.should_quit() {
        let mode = PaceMode::from_u8(sh.mode.load(Ordering::SeqCst));
        period = frame_period(trx64_daemon::machine_model(&state).timing.frame_rate);
        if mode != last_mode {
            last_mode = mode;
            deadlines = Deadlines::new(Instant::now(), period);
        }
        warp_check += 1;
        if warp_check >= 10 {
            warp_check = 0;
            warp = engine.is_warp();
        }

        if warp {
            // As fast as the machine runs; the window shows what it can.
            let (tick, new_picture) = emulate(&mut scratch, &mut last_seq);
            if new_picture {
                handoff(&mut scratch);
            }
            if tick.running {
                deadlines = Deadlines::new(Instant::now(), period);
                continue;
            }
        }

        // Vsync makes the display the clock — only sane when the display runs at (nearly)
        // the C64's rate. A 60 Hz display under PAL or a 144 Hz one would run the machine
        // 20% or 190% fast; pace by the exact timer instead (presents stay on vblank).
        let mode = if mode == PaceMode::Vsync {
            let by_timer = !display_matches(sh.display_mhz.load(Ordering::Relaxed), period);
            sh.vsync_by_timer.store(by_timer, Ordering::Relaxed);
            if by_timer {
                PaceMode::Timer
            } else {
                mode
            }
        } else {
            sh.vsync_by_timer.store(false, Ordering::Relaxed);
            mode
        };

        match mode {
            PaceMode::Vsync => {
                // The display is the clock: emulate, hand over, and wait until the window
                // presented it (Fifo returns at vblank).
                let (tick, new_picture) = emulate(&mut scratch, &mut last_seq);
                // Counted BEFORE the handoff: the window may present before this thread
                // gets to wait, and that present must end the wait, not be missed.
                let seen = *sh.presents.lock().unwrap();
                if new_picture {
                    handoff(&mut scratch);
                }
                if tick.running && tick.cycles > 0 && !new_picture {
                    continue; // the cold first frame: no picture yet, go again
                }
                if new_picture && tick.running {
                    let presents = sh.presents.lock().unwrap();
                    let timed_out = match sh.presented_cv.wait_timeout_while(presents, Duration::from_millis(100), |p| {
                        *p == seen && !sh.stop.load(Ordering::SeqCst)
                    }) {
                        Ok((_, r)) => r.timed_out(),
                        Err(e) => e.into_inner().1.timed_out(),
                    };
                    if !timed_out && !sh.present_failed.load(Ordering::SeqCst) {
                        deadlines = Deadlines::new(Instant::now(), period);
                    } else {
                        // No vblank paced this frame (minimised, occluded): keep the
                        // model's rate by the timer instead of running at the timeout's.
                        let d = deadlines.next(Instant::now(), period);
                        sleeper.sleep_until(d);
                    }
                } else {
                    // Paused or rewinding: no present will come to wake us.
                    let d = deadlines.next(Instant::now(), period);
                    sleeper.sleep_until(d);
                }
            }
            PaceMode::Vrr | PaceMode::Timer => {
                // The frame is due at `d`. Start emulating just early enough (the recent
                // worst case + 1 ms) to have it done, then hand it over AT `d` — so the
                // present time does not inherit the emulation time's variance, and the
                // picture is as fresh as it can be (input sampled ~lead before display).
                let d = deadlines.next(Instant::now(), period);
                if let Some(start) = d.checked_sub(cost.lead(period)) {
                    sleeper.sleep_until(start);
                }
                let t0 = Instant::now();
                let (tick, new_picture) = emulate(&mut scratch, &mut last_seq);
                if tick.cycles > 0 {
                    cost.record(t0.elapsed());
                }
                if new_picture {
                    sleeper.sleep_until(d);
                    handoff(&mut scratch);
                } else if tick.running && tick.cycles > 0 {
                    // The cold first frame (no picture yet): go again for this deadline.
                    let (_, new_picture) = emulate(&mut scratch, &mut last_seq);
                    if new_picture {
                        sleeper.sleep_until(d);
                        handoff(&mut scratch);
                    }
                }
            }
        }
    }
}

// ── platform timing ───────────────────────────────────────────────────────────

#[cfg(windows)]
mod sys {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateWaitableTimerExW,
        SetWaitableTimer, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
        TIMER_ALL_ACCESS,
    };

    /// Spin this long before a deadline instead of trusting the timer to the microsecond.
    const SPIN: Duration = Duration::from_micros(700);

    /// A high-resolution waitable timer (Windows 10 1803+; ~0.5 ms accuracy, no global
    /// `timeBeginPeriod`), falling back to `std::thread::sleep` if unavailable.
    pub struct PreciseSleeper {
        timer: HANDLE,
    }

    impl PreciseSleeper {
        pub fn new() -> Self {
            // SAFETY: plain Win32 call with null attributes/name; checked below.
            let timer = unsafe {
                CreateWaitableTimerExW(
                    std::ptr::null(),
                    std::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            };
            Self { timer }
        }

        pub fn sleep_until(&mut self, deadline: Instant) {
            let now = Instant::now();
            if deadline <= now {
                return;
            }
            let coarse = deadline - now;
            if coarse > SPIN {
                let wait = coarse - SPIN;
                if self.timer.is_null() {
                    std::thread::sleep(wait);
                } else {
                    // Relative due time in 100 ns units, negative = relative.
                    let due: i64 = -((wait.as_nanos() / 100) as i64).max(1);
                    // SAFETY: valid timer handle owned by self; no completion routine.
                    unsafe {
                        if SetWaitableTimer(self.timer, &due, 0, None, std::ptr::null(), 0) != 0 {
                            WaitForSingleObject(self.timer, INFINITE);
                        } else {
                            std::thread::sleep(wait);
                        }
                    }
                }
            }
            while Instant::now() < deadline {
                std::hint::spin_loop();
            }
        }
    }

    impl Drop for PreciseSleeper {
        fn drop(&mut self) {
            if !self.timer.is_null() {
                // SAFETY: handle created by us, closed once.
                unsafe { CloseHandle(self.timer) };
            }
        }
    }

    /// Registers the thread with MMCSS's "Games" task for the guard's lifetime, so the
    /// scheduler favours it (the same class Windows gives game render threads).
    pub struct GameThread(HANDLE);

    impl GameThread {
        pub fn enter() -> Self {
            let name: Vec<u16> = "Games\0".encode_utf16().collect();
            let mut index = 0u32;
            // SAFETY: NUL-terminated wide string, valid out-pointer.
            Self(unsafe { AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut index) })
        }
    }

    impl Drop for GameThread {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the handle AvSetMmThreadCharacteristicsW returned.
                unsafe { AvRevertMmThreadCharacteristics(self.0) };
            }
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use std::time::{Duration, Instant};

    const SPIN: Duration = Duration::from_micros(1500);

    /// Generic fallback (P7 adds `clock_nanosleep(TIMER_ABSTIME)` / mach timers).
    pub struct PreciseSleeper;
    impl PreciseSleeper {
        pub fn new() -> Self {
            Self
        }
        pub fn sleep_until(&mut self, deadline: Instant) {
            let now = Instant::now();
            if deadline > now + SPIN {
                std::thread::sleep(deadline - now - SPIN);
            }
            while Instant::now() < deadline {
                std::hint::spin_loop();
            }
        }
    }

    pub struct GameThread;
    impl GameThread {
        pub fn enter() -> Self {
            GameThread
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAL_HZ: f64 = 985_248.0 / 19_656.0;
    const NTSC_HZ: f64 = 1_022_730.0 / 17_095.0;

    fn mean_period_ms(hz: f64, frames: u64) -> f64 {
        let t0 = Instant::now();
        let period = frame_period(hz);
        let mut d = Deadlines::new(t0, period);
        let mut last = t0;
        for _ in 0..frames {
            // Pretend we were always ready right after the previous deadline.
            last = d.next(last, period);
        }
        last.duration_since(t0).as_secs_f64() * 1000.0 / frames as f64
    }

    #[test]
    fn pal_and_ntsc_periods_are_exact_and_do_not_drift() {
        // PAL 50.1246 Hz = 19.9503 ms, NTSC 59.826 Hz = 16.7151 ms, averaged over 10 000
        // frames (3+ minutes): the schedule's mean equals the model's period to well under
        // a microsecond, i.e. nothing accumulates.
        let pal = mean_period_ms(PAL_HZ, 10_000);
        let ntsc = mean_period_ms(NTSC_HZ, 10_000);
        assert!((pal - 1000.0 / PAL_HZ).abs() < 1e-6, "PAL mean {pal} ms");
        assert!((ntsc - 1000.0 / NTSC_HZ).abs() < 1e-6, "NTSC mean {ntsc} ms");
        assert!((pal - 19.9503).abs() < 1e-4, "PAL {pal}");
        assert!((ntsc - 16.7151).abs() < 1e-4, "NTSC {ntsc}");
    }

    #[test]
    fn a_stall_re_anchors_instead_of_racing() {
        let t0 = Instant::now();
        let p = frame_period(PAL_HZ);
        let mut d = Deadlines::new(t0, p);
        d.next(t0, p);
        // A breakpoint holds the thread for a second.
        let late = t0 + Duration::from_secs(1);
        assert_eq!(d.next(late, p), late, "re-anchored at now, not a burst of catch-up frames");
        assert_eq!(d.next(late, p), late + p, "then one period at a time again");
    }

    #[test]
    fn a_model_switch_changes_the_period_without_a_jump() {
        let t0 = Instant::now();
        let pal = frame_period(PAL_HZ);
        let ntsc = frame_period(NTSC_HZ);
        let mut d = Deadlines::new(t0, pal);
        let a = d.next(t0, pal);
        assert_eq!(a, t0 + pal);
        let b = d.next(a, ntsc);
        assert_eq!(b, a + ntsc, "the new period starts from the last deadline");
    }

    #[test]
    fn interval_stats_report_mean_and_spread() {
        let mut s = Intervals::new(8);
        let t0 = Instant::now();
        for i in 0..5u64 {
            s.mark(t0 + Duration::from_millis(20 * i));
        }
        let (mean, sd, n) = s.summary().unwrap();
        assert_eq!(n, 4);
        assert!((mean - 20.0).abs() < 1e-9 && sd < 1e-9);
    }

    #[test]
    fn only_a_display_near_the_c64_rate_may_drive_vsync() {
        let pal = frame_period(PAL_HZ);
        let ntsc = frame_period(NTSC_HZ);
        assert!(display_matches(50_000, pal), "a 50 Hz mode runs PAL 0.25% slow: fine");
        assert!(display_matches(59_940, ntsc), "59.94 Hz is 0.19% off NTSC");
        assert!(display_matches(60_000, ntsc));
        assert!(!display_matches(60_000, pal), "60 Hz would run PAL 20% fast");
        assert!(!display_matches(144_000, pal));
        assert!(!display_matches(0, pal), "unknown refresh: do not trust it");
    }

    #[test]
    fn mode_names_round_trip() {
        for m in [PaceMode::Vrr, PaceMode::Vsync, PaceMode::Timer] {
            assert_eq!(PaceMode::parse(m.name()), Some(m));
            assert_eq!(PaceMode::from_u8(m.to_u8()), m);
        }
    }
}
