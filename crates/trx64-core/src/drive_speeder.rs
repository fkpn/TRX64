//! Drive speeder boards (fork, P6): hardware fitted inside a 1541 that adds ROM, control
//! registers and a faster CPU clock to the stock electronics.
//!
//! Ported from Denise (piciji/denise, GPL-3.0), `emulation/libc64/disk/drive/drive.cpp`
//! (`cpuRead` / `cpuWrite`, the `speeder` branches) and `profdos.cpp`.
//!
//! # Professional DOS Release 4 (Denise `speeder == 7`)
//!
//! The board carries a 16 KiB ROM (Denise's "expanded" firmware slot):
//!
//! | CPU address     | read                                                                 |
//! |-----------------|----------------------------------------------------------------------|
//! | `$6000-$6FFF`   | board ROM `$0000-$0FFF`                                              |
//! | `$7000-$7FFF`   | board ROM through the GCR encoder: the address's nibble lines are   |
//! |                 | remapped by the previous access (`nibble`), see [`Speeder::encoder`] |
//! | `$E000-$FFFF`   | board ROM `$2000-$3FFF` (replaces the top of the DOS)                |
//! | everything else | the stock 1541 map ($C000-$DFFF stays the DOS ROM), RAM expansion    |
//!
//! A write to an address with `A14 A13 A11` all set (`(addr & $6800) == $6800`) is the
//! clock control and goes nowhere else: `A1` → 1 MHz, else `A2` → 2 MHz, else automatic.
//! In automatic mode every access sets the speed of the cycles after it: `A14` clear
//! (RAM, the VIAs, `$8000-$BFFF`) runs at 2 MHz, `A14` set (`$4000-$7FFF`, `$C000-$FFFF`)
//! at 1 MHz. The board powers on at 1 MHz with automatic mode off.
//!
//! # The 2 MHz clock in TRX64's drive model
//!
//! The drive's `core.clk` counts CPU cycles; the VIAs count them too, so their timers run
//! twice as fast at 2 MHz, as on the board. Two things are tied to real time and are
//! corrected here:
//!
//! * **The C64.** The run loop stops at `stop_clk`, the drive clock that matches the C64's
//!   time at 1 MHz. A cycle at 2 MHz takes half the time, so every two fast cycles move
//!   `stop_clk` on by one ([`Speeder::take_credit`]).
//! * **The disk.** The rotation converts clock deltas to real time with its `frequency`
//!   (0 = 1 MHz, 1 = 2 MHz). At every speed change the platter is first brought up to the
//!   change at the old speed, then the frequency follows (without `rotation_init`: the
//!   read circuit keeps its state, as Denise's `setCycleSpeed` does).

use std::sync::Arc;

/// Size of a Professional DOS board ROM.
pub const PROFDOS_ROM_SIZE: usize = 0x4000;

/// The board fitted in a drive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SpeederKind {
    #[default]
    #[serde(rename = "none")]
    None,
    /// Professional DOS Release 4 (Denise "ProfDOS R3/R4 1541").
    #[serde(rename = "profdos-r4")]
    ProfDosR4,
}

impl SpeederKind {
    pub fn name(self) -> &'static str {
        match self {
            SpeederKind::None => "none",
            SpeederKind::ProfDosR4 => "profdos-r4",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace(['_', ' '], "-").as_str() {
            "none" | "off" | "stock" => Some(SpeederKind::None),
            "profdos-r4" | "profdos" | "profdos-r3" | "prof-dos" | "professional-dos" | "professionaldos" => {
                Some(SpeederKind::ProfDosR4)
            }
            _ => None,
        }
    }

    /// The size of the board ROM this kind takes, or `None` without a board.
    pub fn rom_size(self) -> Option<usize> {
        match self {
            SpeederKind::None => None,
            SpeederKind::ProfDosR4 => Some(PROFDOS_ROM_SIZE),
        }
    }
}

/// The board's state for a checkpoint ([`crate::drive::DrivePart`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeederState {
    pub nibble: u8,
    pub auto_speed: bool,
    pub fast: bool,
    /// Fast cycles not yet credited to `stop_clk`, relative to `core.clk` (the open fast
    /// segment started at `core.clk - open_fast`).
    pub open_fast: u64,
    pub half: bool,
}

/// The board in a checkpoint: which one, and its registers. Its ROM is not in a checkpoint
/// (Spec 870 §9: the host gives ROMs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeederPart {
    pub kind: SpeederKind,
    #[serde(flatten)]
    pub state: SpeederState,
}

/// A drive's speeder board: its kind, ROM and the registers it adds.
#[derive(Clone, Debug, Default)]
pub struct Speeder {
    pub kind: SpeederKind,
    /// The board ROM (Denise's "expanded" firmware). `None`: the drive ROM's 16 KiB DOS
    /// stands in, as in Denise when no expanded firmware is loaded.
    rom: Option<Arc<Vec<u8>>>,
    /// The GCR encoder's latched nibble (Denise `nibble`).
    nibble: u8,
    /// Automatic speed selection by address (Denise `profDosAutoSpeed`).
    auto_speed: bool,
    /// The CPU runs at 2 MHz.
    fast: bool,
    /// `core.clk` where the open 2 MHz segment began (meaningful while `fast`).
    seg_start: u64,
    /// Fast cycles of closed segments, not yet credited to `stop_clk`.
    fast_cycles: u64,
    /// Half a drive cycle of credit carried over (an odd number of fast cycles).
    half: bool,
}

/// What a bus access does once the board has seen it.
pub enum Access {
    /// The board answered the read.
    Value(u8),
    /// The board took the write; nothing else sees it.
    Taken,
    /// The stock map (and the RAM expansion) decide.
    Pass,
}

impl Speeder {
    pub fn fitted(&self) -> bool {
        self.kind != SpeederKind::None
    }

    pub fn has_rom(&self) -> bool {
        self.rom.is_some()
    }

    /// Fit a board (or remove it with [`SpeederKind::None`]). The ROM is kept for a board
    /// of the same size; the registers come up as at power-on.
    pub fn set_kind(&mut self, kind: SpeederKind) {
        if kind.rom_size() != self.kind.rom_size() && kind != SpeederKind::None {
            self.rom = None;
        }
        self.kind = kind;
    }

    /// The board ROM, or `None` to fall back to the drive ROM. Refused when the size does not
    /// fit the board.
    pub fn set_rom(&mut self, rom: Option<Vec<u8>>) -> Result<(), String> {
        match rom {
            None => self.rom = None,
            Some(r) => {
                let want = self.kind.rom_size().unwrap_or(PROFDOS_ROM_SIZE);
                if r.len() != want {
                    return Err(format!("a {} board ROM is {} bytes, not {}", self.kind.name(), want, r.len()));
                }
                self.rom = Some(Arc::new(r));
            }
        }
        Ok(())
    }

    /// Power-on / drive reset (Denise `Drive::power`): 1 MHz, automatic mode off, nibble 0.
    /// The drive clock restarts at 0 with the reset, so nothing is owed.
    pub fn reset(&mut self) {
        self.nibble = 0;
        self.auto_speed = false;
        self.fast = false;
        self.seg_start = 0;
        self.fast_cycles = 0;
        self.half = false;
    }

    pub fn is_fast(&self) -> bool {
        self.fast
    }

    /// The board ROM byte at `off` (masked to the ROM), with the drive ROM's 16 KiB DOS
    /// standing in when no board ROM is loaded.
    #[inline]
    fn rom_byte(&self, drive_rom: &[u8; 0x8000], off: usize) -> u8 {
        match &self.rom {
            Some(r) => r[off & (r.len() - 1)],
            None => drive_rom[0x4000 | (off & 0x3fff)],
        }
    }

    /// Denise `readProfDosEncoder`: in `$7000-$7FFF` the address's nibble lines are rebuilt
    /// from the previous access's nibble — `A11` clear: `A7-A4` take the latched nibble;
    /// `A11` set: `A7-A4` take the latched nibble and `A3-A0` the address's `A7-A4`. The
    /// low nibble of the resulting address is latched. `latch` false: a peek, no change.
    #[inline]
    fn encoder(&mut self, drive_rom: &[u8; 0x8000], addr: u16, latch: bool) -> u8 {
        let mut a = addr;
        if (a & 0xf000) == 0x7000 {
            let n = self.nibble as u16;
            if a & 0x0800 == 0 {
                a = (a & 0xff0f) | (n << 4);
            } else {
                a = (a & 0xff00) | (n << 4) | ((a >> 4) & 15);
            }
            if latch {
                self.nibble = (a & 15) as u8;
            }
        }
        self.rom_byte(drive_rom, (a & 0x1fff) as usize)
    }

    /// The speed for the cycles after an access at `clk`. Returns whether it changed, so the
    /// caller can bring the platter up to `clk` first and then switch its frequency.
    #[inline]
    fn set_fast(&mut self, fast: bool, clk: u64) -> bool {
        if fast == self.fast {
            return false;
        }
        if self.fast {
            self.fast_cycles += clk.saturating_sub(self.seg_start);
        } else {
            self.seg_start = clk;
        }
        self.fast = fast;
        true
    }

    /// A read at `addr`, `clk` the live drive clock. `speed_changed` is set when the access
    /// switched the clock.
    #[inline]
    pub fn read(&mut self, drive_rom: &[u8; 0x8000], addr: u16, clk: u64, speed_changed: &mut bool) -> Access {
        match self.kind {
            SpeederKind::None => Access::Pass,
            SpeederKind::ProfDosR4 => {
                if self.auto_speed {
                    *speed_changed |= self.set_fast(addr & 0x4000 == 0, clk);
                }
                match addr & 0xe000 {
                    0x6000 => Access::Value(self.encoder(drive_rom, addr, true)),
                    0xe000 => Access::Value(self.rom_byte(drive_rom, 0x2000 | (addr & 0x1fff) as usize)),
                    _ => Access::Pass,
                }
            }
        }
    }

    /// A write at `addr` (Denise `cpuWrite`, `speeder == 7`).
    #[inline]
    pub fn write(&mut self, addr: u16, clk: u64, speed_changed: &mut bool) -> Access {
        match self.kind {
            SpeederKind::None => Access::Pass,
            SpeederKind::ProfDosR4 => {
                if (addr & 0x6800) == 0x6800 {
                    // Denise `profDosClockControl`.
                    self.auto_speed = false;
                    let fast = if addr & 2 != 0 {
                        false
                    } else if addr & 4 != 0 {
                        true
                    } else {
                        self.auto_speed = true;
                        addr & 0x4000 == 0
                    };
                    *speed_changed |= self.set_fast(fast, clk);
                    return Access::Taken;
                }
                if self.auto_speed {
                    *speed_changed |= self.set_fast(addr & 0x4000 == 0, clk);
                }
                Access::Pass
            }
        }
    }

    /// A side-effect-free read for the monitor: the board's ROM windows, or `None`.
    pub fn peek(&self, drive_rom: &[u8; 0x8000], addr: u16) -> Option<u8> {
        match self.kind {
            SpeederKind::None => None,
            SpeederKind::ProfDosR4 => match addr & 0xe000 {
                0x6000 => Some(self.clone().encoder(drive_rom, addr, false)),
                0xe000 => Some(self.rom_byte(drive_rom, 0x2000 | (addr & 0x1fff) as usize)),
                _ => None,
            },
        }
    }

    /// The drive cycles `stop_clk` moves on for the 2 MHz cycles run up to `clk`: every two
    /// fast cycles take the time of one 1 MHz cycle, so the run goes on for one more.
    #[inline]
    pub fn take_credit(&mut self, clk: u64) -> u64 {
        if self.fast {
            self.fast_cycles += clk.saturating_sub(self.seg_start);
            self.seg_start = clk;
        }
        if self.fast_cycles == 0 {
            return 0;
        }
        let total = self.fast_cycles + self.half as u64;
        self.fast_cycles = 0;
        self.half = total & 1 != 0;
        total / 2
    }

    pub fn state(&self, clk: u64) -> SpeederState {
        SpeederState {
            nibble: self.nibble,
            auto_speed: self.auto_speed,
            fast: self.fast,
            open_fast: self.fast_cycles + if self.fast { clk.saturating_sub(self.seg_start) } else { 0 },
            half: self.half,
        }
    }

    pub fn restore_state(&mut self, s: &SpeederState, clk: u64) {
        self.nibble = s.nibble;
        self.auto_speed = s.auto_speed;
        self.fast = s.fast;
        self.half = s.half;
        // Everything owed comes back as one segment ending at `clk`.
        if s.fast {
            self.fast_cycles = 0;
            self.seg_start = clk.saturating_sub(s.open_fast);
        } else {
            self.fast_cycles = s.open_fast;
            self.seg_start = clk;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profdos() -> (Speeder, Box<[u8; 0x8000]>) {
        let mut s = Speeder::default();
        s.set_kind(SpeederKind::ProfDosR4);
        let rom: Vec<u8> = (0..PROFDOS_ROM_SIZE).map(|i| (i ^ (i >> 8)) as u8).collect();
        s.set_rom(Some(rom)).unwrap();
        (s, Box::new([0u8; 0x8000]))
    }

    #[test]
    fn the_encoder_remaps_the_nibble_lines_from_the_previous_access() {
        let (mut s, d) = profdos();
        let rom = |a: usize| (a ^ (a >> 8)) as u8;
        // $6xxx is plain ROM and latches nothing.
        let mut ch = false;
        assert!(matches!(s.read(&d, 0x6123, 0, &mut ch), Access::Value(v) if v == rom(0x0123)));
        // $7000-$77FF: A7-A4 from the nibble (0), which then latches A3-A0 = 5.
        assert!(matches!(s.read(&d, 0x70a5, 0, &mut ch), Access::Value(v) if v == rom(0x1005)));
        assert_eq!(s.nibble, 5);
        // $7800-$7FFF: A7-A4 from the nibble (5), A3-A0 from the address's A7-A4 (c).
        assert!(matches!(s.read(&d, 0x78c3, 0, &mut ch), Access::Value(v) if v == rom(0x185c)));
        assert_eq!(s.nibble, 0xc);
        // $E000 is the board ROM's second half.
        assert!(matches!(s.read(&d, 0xe010, 0, &mut ch), Access::Value(v) if v == rom(0x2010)));
        // $C000 and $8000 are the stock map's.
        assert!(matches!(s.read(&d, 0xc000, 0, &mut ch), Access::Pass));
        assert!(!ch, "automatic mode is off at power-on: no speed change");
    }

    #[test]
    fn the_clock_control_and_automatic_mode_credit_fast_cycles() {
        let (mut s, d) = profdos();
        let mut ch = false;
        // $6800: A1, A2 clear → automatic; A14 set → 1 MHz now. Taken.
        assert!(matches!(s.write(0x6800, 10, &mut ch), Access::Taken));
        assert!(s.auto_speed && !s.fast);
        // A RAM access (A14 clear) at clk 20 → 2 MHz from there.
        s.read(&d, 0x0300, 20, &mut ch);
        assert!(s.fast && ch);
        // A ROM access at clk 31 → 1 MHz: 11 fast cycles.
        s.read(&d, 0xc000, 31, &mut ch);
        assert!(!s.fast);
        assert_eq!(s.take_credit(40), 5, "11 fast cycles = 5.5 cycles of time saved");
        // The half carries: 3 more fast cycles plus the carried one make 4 → 2.
        s.read(&d, 0x1c00, 40, &mut ch);
        assert_eq!(s.take_credit(43), 2);
        assert_eq!(s.take_credit(43), 0);
        // $6802: A1 → forced 1 MHz, automatic off.
        s.write(0x6802, 50, &mut ch);
        assert!(!s.auto_speed && !s.fast);
        // $6804: A2 → forced 2 MHz.
        s.write(0x6804, 60, &mut ch);
        assert!(s.fast);
        s.read(&d, 0xc000, 70, &mut ch); // automatic off: no change
        assert!(s.fast);
        // Fast 43-50 (still on from the VIA access) and 60-70: 17 cycles → 8, half carried.
        assert_eq!(s.take_credit(70), 8);
        // A write elsewhere passes.
        assert!(matches!(s.write(0x0300, 71, &mut ch), Access::Pass));
    }

    #[test]
    fn state_round_trips_with_the_open_segment() {
        let (mut s, d) = profdos();
        let mut ch = false;
        s.write(0x6800, 0, &mut ch);
        s.read(&d, 0x0300, 100, &mut ch);
        let st = s.state(107);
        assert_eq!(st.open_fast, 7);
        let mut t = Speeder::default();
        t.set_kind(SpeederKind::ProfDosR4);
        t.restore_state(&st, 107);
        assert_eq!(t.take_credit(109), s.take_credit(109));
    }

    #[test]
    fn names_parse() {
        assert_eq!(SpeederKind::parse("ProfDOS-R4"), Some(SpeederKind::ProfDosR4));
        assert_eq!(SpeederKind::parse("off"), Some(SpeederKind::None));
        assert_eq!(SpeederKind::parse("phantom"), None);
    }
}
