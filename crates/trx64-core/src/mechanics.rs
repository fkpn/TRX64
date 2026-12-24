//! Optional drive mechanics: the spindle motor's spin-up and spin-down, and the
//! stepper motor's settle time. Not part of VICE, which turns the disk at full speed
//! the moment the motor bit goes on and moves the head the moment a phase is
//! written. The model is Denise's "Emulate mechanics"
//! (`emulation/libc64/disk/drive/mechanics.cpp`, GPL-3.0), off by default there
//! and here, so a drive without it stays VICE-exact.
//!
//! * **Motor.** After a motor edge the disk speed follows
//!   `1 - 0.4^(t * acceleration / 65536)` up, or `0.4^(t * deceleration / 65536)`
//!   down, with `t` in units of 256 µs. The curve is held for 256 µs at a time
//!   (Denise steps it there), ends at 0.999 / 0.001 of full speed, and the
//!   whole ramp lasts at most 0.7 s. A motor edge in the middle of a ramp starts
//!   the new one as far in as the old one had left to go. While the disk is
//!   still spinning down after the motor bit went off it keeps passing under
//!   the head.
//! * **Stepper.** A step written while the motor runs lands `stepper` µs later.
//!   A new port B write before then lands the pending step at once and starts
//!   the next one.

use serde::{Deserialize, Serialize};

/// The longest a ramp lasts (Denise `MaxAccDecMotorTime`), in µs.
pub const MAX_RAMP_US: u64 = 700_000;
/// The motor curve is held this long between steps (Denise recomputes it every
/// 256 drive cycles), in µs.
pub const CURVE_STEP_US: u64 = 256;

/// The settings, as Denise's "Drive mechanics" page has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MechanicsConfig {
    pub enabled: bool,
    /// Spin-up slope (Denise default 704). 0 = full speed at once.
    pub acceleration: u16,
    /// Spin-down slope (Denise default 256). 0 = stops at once.
    pub deceleration: u16,
    /// Stepper settle time in µs (Denise default 9.0 ms). 0 = at once.
    pub stepper_us: u32,
}

impl Default for MechanicsConfig {
    fn default() -> Self {
        Self { enabled: false, acceleration: 704, deceleration: 256, stepper_us: 9000 }
    }
}

impl MechanicsConfig {
    /// One-line description for the cockpit.
    pub fn describe(&self) -> String {
        format!(
            "{} (acceleration {}, deceleration {}, stepper {:.1} ms)",
            if self.enabled { "on" } else { "off" },
            self.acceleration,
            self.deceleration,
            self.stepper_us as f64 / 1000.0
        )
    }
}

/// A motor ramp under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ramp {
    /// Spinning up (motor on) or down (motor off).
    pub up: bool,
    /// Time into the ramp, in half-µs (one 2 MHz drive cycle each).
    pub elapsed: u64,
}

impl Ramp {
    /// Fraction of full speed at the 256 µs step this ramp is in.
    pub fn factor(&self, cfg: &MechanicsConfig) -> f64 {
        let steps = (self.elapsed / (2 * CURVE_STEP_US)) as f64;
        if self.up {
            1.0 - 0.4f64.powf(steps * cfg.acceleration as f64 / 65536.0)
        } else {
            0.4f64.powf(steps * cfg.deceleration as f64 / 65536.0)
        }
    }

    /// The ramp has run its course: full speed reached, or the disk stopped.
    pub fn done(&self, cfg: &MechanicsConfig) -> bool {
        if self.elapsed >= 2 * MAX_RAMP_US {
            return true;
        }
        let f = self.factor(cfg);
        if self.up {
            f >= 0.999
        } else {
            f <= 0.001
        }
    }

    /// Half-µs left before the curve moves to its next step.
    pub fn to_next_step(&self) -> u64 {
        2 * CURVE_STEP_US - self.elapsed % (2 * CURVE_STEP_US)
    }
}

/// The mechanics state a drive carries (settings and what is under way).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mechanics {
    pub config: MechanicsConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ramp: Option<Ramp>,
    /// A step written and not landed yet: (step, drive clock it lands at).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_step: Option<(i32, u64)>,
}

impl Mechanics {
    /// The motor bit changed. Starts the ramp the new direction needs (Denise
    /// `motorChangeInit`): one already under way hands over the time it had left.
    pub fn motor_edge(&mut self, on: bool) {
        let slope = if on { self.config.acceleration } else { self.config.deceleration };
        if !self.config.enabled || slope == 0 {
            self.ramp = None;
            return;
        }
        let elapsed = match self.ramp {
            Some(r) => (2 * MAX_RAMP_US).saturating_sub(r.elapsed),
            None => 0,
        };
        let r = Ramp { up: on, elapsed };
        self.ramp = (!r.done(&self.config)).then_some(r);
    }

    /// Drive cycles a stepper move takes to land at the given drive clock
    /// frequency (0 = 1 MHz, 1 = 2 MHz). 0 = lands at once.
    pub fn stepper_cycles(&self, frequency: usize) -> u64 {
        if !self.config.enabled {
            return 0;
        }
        (self.config.stepper_us as u64) << frequency
    }

    /// Settings changed: drop anything under way when the model goes off.
    pub fn set_config(&mut self, config: MechanicsConfig) {
        self.config = config;
        if !config.enabled {
            self.ramp = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> MechanicsConfig {
        MechanicsConfig { enabled: true, ..Default::default() }
    }

    #[test]
    fn the_defaults_spin_up_in_about_180_ms_and_down_in_about_half_a_second() {
        let cfg = on();
        let time_to = |up: bool| {
            let mut r = Ramp { up, elapsed: 0 };
            while !r.done(&cfg) {
                r.elapsed += 2 * CURVE_STEP_US;
            }
            r.elapsed / 2
        };
        let up = time_to(true);
        let down = time_to(false);
        assert!((175_000..=185_000).contains(&up), "spin-up {up} µs");
        assert!((490_000..=500_000).contains(&down), "spin-down {down} µs");
    }

    #[test]
    fn an_edge_mid_ramp_hands_over_the_time_left() {
        let mut m = Mechanics { config: on(), ..Default::default() };
        m.motor_edge(true);
        assert_eq!(m.ramp, Some(Ramp { up: true, elapsed: 0 }));
        m.ramp.as_mut().unwrap().elapsed = 2 * 600_000;
        m.motor_edge(false);
        assert_eq!(m.ramp, Some(Ramp { up: false, elapsed: 2 * 100_000 }));
        // Off, or a zero slope: no ramp at all.
        m.config.acceleration = 0;
        m.motor_edge(true);
        assert_eq!(m.ramp, None);
        m.set_config(MechanicsConfig::default());
        m.motor_edge(false);
        assert_eq!(m.ramp, None);
        assert_eq!(m.stepper_cycles(0), 0);
    }

    #[test]
    fn the_stepper_settle_time_doubles_in_cycles_at_2_mhz() {
        let m = Mechanics { config: on(), ..Default::default() };
        assert_eq!(m.stepper_cycles(0), 9000);
        assert_eq!(m.stepper_cycles(1), 18000);
    }
}
