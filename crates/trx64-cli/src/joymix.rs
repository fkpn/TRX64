//! Joystick input from more than one host source (fork, P2a).
//!
//! The daemon's `session/joystick_set` replaces a port's whole state, so two sources
//! writing the same port — the keyboard joystick (WASD + Space) and a gamepad — would
//! undo each other: releasing W would also cancel the pad's "up". This keeps each
//! source's state per port, ORs them like wired-OR switches on a real control port, and
//! reports when the combined state changed (only then does anything go to the daemon).

/// The five switches of a C64 joystick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JoyBits {
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub fire: bool,
}

impl JoyBits {
    pub fn or(self, o: JoyBits) -> JoyBits {
        JoyBits {
            up: self.up | o.up,
            down: self.down | o.down,
            left: self.left | o.left,
            right: self.right | o.right,
            fire: self.fire | o.fire,
        }
    }

    pub fn is_idle(self) -> bool {
        self == JoyBits::default()
    }
}

/// Who is pushing the switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoySource {
    /// The window's WASD + Space joystick (`/joystick port1|port2`).
    Keyboard = 0,
    /// Gamepads (all pads on one port already ORed by the gamepad thread).
    Pad = 1,
}

const SOURCES: usize = 2;

/// Per-source, per-port state and what the daemon was last told.
#[derive(Debug, Default)]
pub struct JoyMix {
    /// `[source][port - 1]`
    held: [[JoyBits; 2]; SOURCES],
    sent: [JoyBits; 2],
}

impl JoyMix {
    /// `source` now holds `bits` on `port` (1 or 2). Returns the port's combined state
    /// when it differs from what the daemon last got.
    pub fn set(&mut self, source: JoySource, port: u8, bits: JoyBits) -> Option<JoyBits> {
        let p = port_index(port)?;
        self.held[source as usize][p] = bits;
        let combined = (0..SOURCES).fold(JoyBits::default(), |acc, s| acc.or(self.held[s][p]));
        if combined == self.sent[p] {
            return None;
        }
        self.sent[p] = combined;
        Some(combined)
    }

    /// Something outside the mixer cleared `port` (e.g. `session/joystick_clear` from a
    /// script): forget what was sent so the next change is sent in full.
    pub fn forget_sent(&mut self, port: u8) {
        if let Some(p) = port_index(port) {
            self.sent[p] = JoyBits::default();
        }
    }
}

fn port_index(port: u8) -> Option<usize> {
    match port {
        1 => Some(0),
        2 => Some(1),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UP: JoyBits = JoyBits { up: true, down: false, left: false, right: false, fire: false };
    const FIRE: JoyBits = JoyBits { up: false, down: false, left: false, right: false, fire: true };

    #[test]
    fn sources_on_one_port_are_ored() {
        let mut m = JoyMix::default();
        assert_eq!(m.set(JoySource::Keyboard, 2, UP), Some(UP));
        assert_eq!(m.set(JoySource::Pad, 2, FIRE), Some(UP.or(FIRE)));
        // Releasing the keyboard's up keeps the pad's fire held.
        assert_eq!(m.set(JoySource::Keyboard, 2, JoyBits::default()), Some(FIRE));
        assert_eq!(m.set(JoySource::Pad, 2, JoyBits::default()), Some(JoyBits::default()));
    }

    #[test]
    fn unchanged_combined_state_sends_nothing() {
        let mut m = JoyMix::default();
        m.set(JoySource::Pad, 1, UP);
        // The keyboard adds what is already held: the port does not change.
        assert_eq!(m.set(JoySource::Keyboard, 1, UP), None);
        assert_eq!(m.set(JoySource::Pad, 1, UP), None);
        // Releasing one of two holders of "up" changes nothing either.
        assert_eq!(m.set(JoySource::Pad, 1, JoyBits::default()), None);
    }

    #[test]
    fn ports_are_independent_and_bad_ports_ignored() {
        let mut m = JoyMix::default();
        assert_eq!(m.set(JoySource::Pad, 1, UP), Some(UP));
        assert_eq!(m.set(JoySource::Pad, 2, FIRE), Some(FIRE));
        assert_eq!(m.set(JoySource::Pad, 0, FIRE), None);
        assert_eq!(m.set(JoySource::Pad, 3, FIRE), None);
    }

    #[test]
    fn forgetting_resends_the_next_state() {
        let mut m = JoyMix::default();
        m.set(JoySource::Pad, 2, UP);
        m.forget_sent(2);
        assert_eq!(m.set(JoySource::Pad, 2, UP), Some(UP));
    }
}
