//! parallel.rs — the C64 user-port ↔ 1541 parallel cable (SpeedDOS, Dolphin DOS 2,
//! Professional DOS and the other "standard" cable speeders).
//!
//! PORT OF: VICE `c64/c64parallel.c` (the `DRIVE_PC_STANDARD` cable) with its drive
//! side in `drive/iec/via1d1541.c` (`store_pra` / `read_pra` / `undump_pra`) and its
//! C64 side in `c64/c64cia2.c` (`store_ciapb` / `pulse_ciapc` / `read_ciapb` /
//! `read_ciaicr`).
//!
//! Wiring of the standard cable:
//!
//! | C64 user port | 1541 VIA1 ($1800)                                       |
//! |---------------|---------------------------------------------------------|
//! | PB0-PB7       | PA0-PA7 (wired-AND: every side can only pull a line low) |
//! | PC2 (out)     | CB1 (in): every CIA2 port-B access pulses it low         |
//! | FLAG2 (in)    | CA2 (out): an access to `$1801` in CA2 pulse mode         |
//!
//! VICE does not model the CA2 pin itself: an access to `$1801` (the handshaking
//! port-A register, not the `$180F` mirror) raises the C64's FLAG when VIA1's PCR
//! has CA2 in pulse-output mode (`PCR & $0E == $0A`). This module does the same.
//!
//! How the two clock domains meet: the drive runs behind the C64 and is caught up at
//! the end of every C64 instruction and before every `$DD00`-`$DDFF` access that
//! needs it. Before a catch-up the C64's port-B output (`cpu_value`) and the other
//! drive's port-A output (`others`) are fed in, so the drive's `$1801` reads see the
//! cable as it stands; the FLAG edges the drive raises are counted in `flags` and
//! handed to CIA2 after the catch-up — the same instant VICE's `ciacore_set_flag`
//! lands, which is also the C64 clock of the catch-up.

/// Which cable hangs off a drive's VIA1 port A (= VICE `drive.parallel_cable`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParallelCableKind {
    /// No cable (`DRIVE_PC_NONE`).
    #[default]
    None,
    /// The standard user-port cable (`DRIVE_PC_STANDARD`): SpeedDOS, Dolphin DOS 2,
    /// Professional DOS, ...
    Standard,
}

impl ParallelCableKind {
    pub fn name(self) -> &'static str {
        match self {
            ParallelCableKind::None => "none",
            ParallelCableKind::Standard => "standard",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "none" | "off" => Some(ParallelCableKind::None),
            "standard" | "on" | "speeddos" | "dolphin" | "dolphindos" => Some(ParallelCableKind::Standard),
            _ => None,
        }
    }
}

/// One drive's end of the cable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParallelCable {
    pub kind: ParallelCableKind,
    /// `parallel_cable_drive_value[dnr]` — what this drive's VIA1 port A drives.
    pub drive_value: u8,
    /// `parallel_cable_cpu_value` — the C64's CIA2 port-B output, fed before each
    /// catch-up (and after each C64 access that may change it).
    pub cpu_value: u8,
    /// The AND of every OTHER drive's `drive_value` on the same cable, fed with
    /// `cpu_value`. `0xff` on a machine with one cabled drive.
    pub others: u8,
    /// FLAG2 falling edges this drive raised since the C64 side last took them.
    pub flags: u32,
    /// The drive's end is a speeder board's chip (a PIA on Prologic DOS Classic and
    /// DolphinDOS 3, the 8520 on ProSpeed 1571), not the drive's own port.
    pub board_end: bool,
}

impl Default for ParallelCable {
    fn default() -> Self {
        ParallelCable { kind: ParallelCableKind::None, drive_value: 0xff, cpu_value: 0xff, others: 0xff, flags: 0, board_end: false }
    }
}

impl ParallelCable {
    #[inline]
    pub fn connected(&self) -> bool {
        self.kind != ParallelCableKind::None
    }

    /// The cable ends at the drive's own port — a 1541's VIA1 port A, a 1570/1571's CIA
    /// port B: plugged in, and no board takes it.
    #[inline]
    pub fn stock_end(&self) -> bool {
        self.connected() && !self.board_end
    }

    /// `parallel_cable_value` — the wired-AND of the C64 and every cabled drive.
    #[inline]
    pub fn value(&self) -> u8 {
        self.cpu_value & self.drive_value & self.others
    }

    /// `parallel_cable_drive_write(type, data, handshake, dnr)`.
    #[inline]
    pub fn drive_write(&mut self, data: u8, handshake: bool) {
        if handshake {
            self.flags = self.flags.saturating_add(1);
        }
        self.drive_value = data;
    }

    /// `parallel_cable_drive_read(type, handshake)`.
    #[inline]
    pub fn drive_read(&mut self, handshake: bool) -> u8 {
        if handshake {
            self.flags = self.flags.saturating_add(1);
        }
        self.value()
    }

    /// Take the pending FLAG edges (the C64 side delivers them to CIA2).
    #[inline]
    pub fn take_flags(&mut self) -> u32 {
        std::mem::take(&mut self.flags)
    }
}

/// via1d1541.c: the access is a handshake when it addresses `VIA_PRA` (`$1801`, not
/// the `$180F` mirror) and CA2 is in pulse-output mode.
#[inline]
pub fn via1_pra_handshake(addr: usize, pcr: u8) -> bool {
    addr == crate::viacore::VIA_PRA && (pcr & 0x0e) == 0x0a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cable_is_a_wired_and() {
        let mut c = ParallelCable { kind: ParallelCableKind::Standard, ..Default::default() };
        c.cpu_value = 0xf0;
        c.drive_write(0x3c, false);
        assert_eq!(c.value(), 0x30);
        assert_eq!(c.flags, 0);
        c.others = 0xfe;
        assert_eq!(c.drive_read(true), 0x30);
        assert_eq!(c.take_flags(), 1);
        assert_eq!(c.flags, 0);
    }

    #[test]
    fn only_the_handshaking_register_in_pulse_mode_raises_flag() {
        use crate::viacore::{VIA_DDRA, VIA_PRA, VIA_PRA_NHS};
        assert!(via1_pra_handshake(VIA_PRA, 0x0a));
        assert!(via1_pra_handshake(VIA_PRA, 0xfb));
        assert!(!via1_pra_handshake(VIA_PRA_NHS, 0x0a));
        assert!(!via1_pra_handshake(VIA_DDRA, 0x0a));
        assert!(!via1_pra_handshake(VIA_PRA, 0x0c));
        assert!(!via1_pra_handshake(VIA_PRA, 0x08));
    }
}
