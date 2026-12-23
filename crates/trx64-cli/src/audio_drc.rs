//! Variable-ratio resampling with dynamic rate control (fork, P1).
//!
//! The SID produces 44 100 samples per EMULATED second; the sound card consumes at its
//! own clock (often 48 000 Hz) per REAL second. Pacing to the display (vsync) or to a
//! timer makes "emulated second" and "real second" differ by a few hundred ppm, and the
//! two crystals differ anyway. Without correction the buffer between them slowly fills
//! (latency grows) or empties (crackle). Upstream absorbed that with ~200 ms of cushion
//! and a drop-oldest governor.
//!
//! This keeps the cushion small (~40 ms) by nudging the resampling ratio instead, within
//! ±0.5% (inaudible, the same bound RetroArch's dynamic rate control uses): consume a
//! little faster when the buffer is above target, a little slower when below.
//!
//! The resampler is a 4-point cubic Hermite interpolator with a fractional read cursor:
//! cheap, real-time safe (no allocation), and plenty for SID output that reSID's own
//! filter has already band-limited.

/// Dynamic-rate-control parameters.
#[derive(Clone, Copy, Debug)]
pub struct DrcConfig {
    /// Buffer level to hold, in source samples.
    pub target: f64,
    /// Largest relative ratio change (0.005 = ±0.5%).
    pub max_adjust: f64,
    /// Smoothing factor for the fill estimate per output callback (0..1, smaller =
    /// smoother). The producer delivers in bursts; the controller must not chase them.
    pub smoothing: f64,
    /// Integral gain per update. A proportional term alone settles OFF target: holding a
    /// 0.2% rate difference needs a permanent 40% fill error. This slow term walks the
    /// level back to the target over tens of seconds.
    pub integral: f64,
}

/// Source samples per output sample, steered by the buffer level.
#[derive(Clone, Debug)]
pub struct RateControl {
    cfg: DrcConfig,
    /// Nominal source/output ratio (44100 / device rate).
    base: f64,
    fill_avg: Option<f64>,
    adjust: f64,
    integ: f64,
}

impl RateControl {
    pub fn new(source_rate: f64, output_rate: f64, cfg: DrcConfig) -> Self {
        Self { cfg, base: source_rate / output_rate, fill_avg: None, adjust: 0.0, integ: 0.0 }
    }

    /// Update from the current buffer level (source samples waiting) and return the
    /// step (source samples per output sample) to use until the next update.
    pub fn update(&mut self, fill: usize) -> f64 {
        let f = fill as f64;
        let avg = match self.fill_avg {
            None => f,
            Some(a) => a + self.cfg.smoothing * (f - a),
        };
        self.fill_avg = Some(avg);
        let error = (avg - self.cfg.target) / self.cfg.target.max(1.0);
        let max = self.cfg.max_adjust;
        // Anti-windup: the integral alone never exceeds the bound.
        self.integ = (self.integ + error * self.cfg.integral).clamp(-max, max);
        self.adjust = (error * max + self.integ).clamp(-max, max);
        self.base * (1.0 + self.adjust)
    }

    /// The current relative adjustment (e.g. +0.0012 = consuming 0.12% fast).
    pub fn adjust(&self) -> f64 {
        self.adjust
    }

    /// The smoothed buffer level, in source samples.
    pub fn fill(&self) -> f64 {
        self.fill_avg.unwrap_or(0.0)
    }

    /// Forget the fill history (a trim or the first start), but keep the integral: the
    /// clocks' rate difference it learned is still true.
    pub fn reset(&mut self) {
        self.fill_avg = None;
        self.adjust = self.integ;
    }
}

/// 4-point cubic Hermite resampler over a stream of mono samples pulled on demand.
#[derive(Clone, Debug, Default)]
pub struct Hermite {
    /// The last four source samples: x[-1], x[0], x[1], x[2] (output is between x0, x1).
    hist: [f32; 4],
    /// Fractional position between hist[1] and hist[2].
    frac: f64,
}

impl Hermite {
    pub fn new() -> Self {
        Self::default()
    }

    /// Produce one output sample, advancing the source cursor by `step`. `next` yields the
    /// following source sample, or `None` on underrun (then the caller outputs silence).
    pub fn next_sample(&mut self, step: f64, mut next: impl FnMut() -> Option<f32>) -> Option<f32> {
        self.frac += step;
        while self.frac >= 1.0 {
            let s = next()?;
            self.hist = [self.hist[1], self.hist[2], self.hist[3], s];
            self.frac -= 1.0;
        }
        let [xm1, x0, x1, x2] = self.hist;
        let t = self.frac as f32;
        // Catmull-Rom form of the cubic Hermite spline.
        let c0 = x0;
        let c1 = 0.5 * (x1 - xm1);
        let c2 = xm1 - 2.5 * x0 + 2.0 * x1 - 0.5 * x2;
        let c3 = 0.5 * (x2 - xm1) + 1.5 * (x0 - x1);
        Some(((c3 * t + c2) * t + c1) * t + c0)
    }

    /// Forget the history (after an underrun or a stream reset).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The production gains (audio.rs): smoothing 0.02, integral 2e-6 per ~10 ms callback.
    const CFG: DrcConfig = DrcConfig { target: 1764.0, max_adjust: 0.005, smoothing: 0.02, integral: 2e-6 };

    #[test]
    fn on_target_the_ratio_is_nominal() {
        let mut rc = RateControl::new(44_100.0, 48_000.0, CFG);
        let step = rc.update(1764);
        assert!((step - 44_100.0 / 48_000.0).abs() < 1e-12);
        assert_eq!(rc.adjust(), 0.0);
    }

    #[test]
    fn above_target_consumes_faster_below_slower_never_past_the_bound() {
        let mut rc = RateControl::new(44_100.0, 48_000.0, CFG);
        let base = 44_100.0 / 48_000.0;
        for _ in 0..500 {
            rc.update(1764 * 10);
        }
        assert!(rc.adjust() > 0.0 && rc.adjust() <= 0.005 + 1e-12);
        assert!(rc.update(1764 * 10) <= base * 1.005 + 1e-12);
        let mut rc = RateControl::new(44_100.0, 48_000.0, CFG);
        for _ in 0..500 {
            rc.update(0);
        }
        assert!(rc.adjust() < 0.0 && rc.adjust() >= -0.005 - 1e-12);
    }

    #[test]
    fn a_buffer_fed_slightly_too_fast_settles_near_target() {
        // Producer delivers 0.2% more than the nominal ratio consumes (a 50.22 Hz display
        // driving a 50.12 Hz machine); the controller must absorb it, not let it grow.
        let mut rc = RateControl::new(44_100.0, 48_000.0, CFG);
        let mut fill = 1764.0f64;
        let callback = 480; // 10 ms of output per callback
        for _ in 0..100_000 {
            // 1000 s simulated: the slow integral term is what brings it back to target.
            let step = rc.update(fill.max(0.0) as usize);
            fill += 441.0 * 1.002; // 10 ms of production
            fill -= callback as f64 * step;
        }
        assert!((fill - 1764.0).abs() < 100.0, "settled at {fill}");
        assert!((rc.adjust() - 0.002).abs() < 0.0015, "adjust {}", rc.adjust());
    }

    #[test]
    fn unity_step_reproduces_the_input_delayed() {
        let src: Vec<f32> = (0..64).map(|i| (i as f32 * 0.3).sin()).collect();
        let mut it = src.iter().copied();
        let mut h = Hermite::new();
        let out: Vec<f32> = (0..60).map(|_| h.next_sample(1.0, || it.next()).unwrap()).collect();
        // With t = 0 the output is x0, two samples behind the newest pulled.
        for i in 2..60 {
            assert!((out[i] - src[i - 2]).abs() < 1e-6, "i={i}");
        }
    }

    #[test]
    fn a_sine_survives_44k1_to_48k() {
        // 1 kHz at 44.1 kHz → 48 kHz: the result must still be a clean 1 kHz sine.
        let f = 1000.0f64;
        let src: Vec<f32> = (0..44_100).map(|n| (2.0 * std::f64::consts::PI * f * n as f64 / 44_100.0).sin() as f32).collect();
        let mut it = src.iter().copied();
        let mut h = Hermite::new();
        let step = 44_100.0 / 48_000.0;
        let out: Vec<f32> = (0..40_000).map(|_| h.next_sample(step, || it.next()).unwrap()).collect();
        // After output m the read position is (m+1)·step − 3 source samples (the cursor
        // has advanced m+1 steps; the interpolated span starts three samples back).
        let mut err = 0.0f64;
        for (m, y) in out.iter().enumerate().skip(100) {
            let t = ((m + 1) as f64 * step - 3.0) / 44_100.0;
            let ideal = (2.0 * std::f64::consts::PI * f * t).sin();
            err = err.max((*y as f64 - ideal).abs());
        }
        assert!(err < 0.01, "max error {err}");
    }

    #[test]
    fn underrun_reports_none() {
        let mut h = Hermite::new();
        assert_eq!(h.next_sample(1.0, || None), None);
    }
}
