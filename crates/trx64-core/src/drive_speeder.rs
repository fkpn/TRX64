//! Drive speeder boards (fork, P6): hardware fitted inside a 1541 or a 1570/1571 that adds
//! ROM, RAM, control registers, a port for the parallel cable or a faster CPU clock to the
//! stock electronics.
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
//! # Disk Demon (Denise `speeder == 16`)
//!
//! Datel's version of the R4 board, with a 32 KiB ROM in two banks. The map is the R4's
//! (`$6000-$7FFF` through the same encoder, `$E000-$FFFF`), but the control decodes
//! differently and is not consumed: a write with `(addr & $6800) == $6800` selects the bank
//! (`A1` clear: the fallback bank, ROM `$4000-$7FFF`; set: the fast bank, `$0000-$3FFF`) and
//! the clock (`A2` set: 2 MHz). There is no automatic mode. The board powers on at 1 MHz
//! on the fast bank.
//!
//! # The Phantom (Denise `speeder == 17`, the Phantom patch)
//!
//! Trilogic's board: a 32 KiB ROM at `$8000-$FFFF`, 8 KiB of RAM at `$6000-$7FFF`, a third
//! VIA at `$1A00` and its own GCR group counter. Its ROM is held here; the rest of the
//! board, and its whole memory map, is the drive's (phantom.rs), as it switches off with
//! its VIA's PB5.
//!
//! # SpeedDOS Expert (fork; no Denise board)
//!
//! The Expert Add-on ROM in the drive at `$8000`: the board ROM (4, 8 or 16 KiB) is read
//! from `$8000` up, `$FF` past its end, up to `$BFFF`; a 32 KiB image (a whole Expert drive
//! ROM, `$8000-$FFFF`) gives its first 16 KiB. `$C000-$FFFF` stays the drive ROM's DOS, so
//! the same Add-on runs on the 35- or the 40-track SpeedDOS. An 8 KiB drive RAM bank at
//! `$8000` or `$A000` covers the ROM where it is fitted. The C64 side enters the Add-on
//! through its jump table at `$8000` (M-E); the DOS has no hook into it.
//!
//! # SuperCard+ (Denise `speeder == 15`)
//!
//! Utilities Unlimited's copier board (Jim Drew, 1988-89), for the 1541 and the 1570/1571:
//! its ROM is read at `$1000-$17FF` (the 2 KiB window of the board ROM, `addr & $7FF`),
//! the open-bus gap of both drives; the 8 KiB of RAM it spools a track into is the drive
//! RAM expansion at `$6000` (`driveram 6000`). The C64 copier software drives it.
//!
//! # Turbo Trans (Denise `speeder == 12`, `turbotrans.cpp`)
//!
//! A 512 KiB RAM disk in the drive, with a 32 KiB DOS ROM; the C64 half is the `turbotrans`
//! fast-loader cartridge (fastloader.rs). Two switches, set by a write to a control window
//! (the written byte does not matter, and the write goes nowhere else):
//!
//! | write to        | does                                                               |
//! |-----------------|--------------------------------------------------------------------|
//! | `$1000-$17FF`   | board ROM on                                                       |
//! | `$0800-$0FFF`   | board ROM off: the drive ROM's DOS shows at `$8000-$FFFF`          |
//! | `$2800-$2FFF`   | RAM window on                                                      |
//! | `$3000-$37FF`   | RAM window off                                                     |
//! | `$4800-$4FFF`   | page 0                                                             |
//! | `$5000-$57FF`   | next page (256 pages of 1 KiB, wrapping)                           |
//!
//! With the RAM window on, `$6800-$6FFF` is the page in the RAM's first 256 KiB and
//! `$7000-$77FF` the page in its second (1 KiB each, mirrored). With the board ROM on,
//! `$C000`, `$A000`, `$8000` and `$E000` read the ROM's four 8 KiB slices in that order; an
//! 8 KiB drive RAM bank at `$A000` (`driveram a000`) covers the `$A000` slice and takes
//! writes only while the board ROM is on. With the board ROM off, `$A000-$BFFF` is the
//! drive ROM even over that bank. The board powers on with its ROM on, the RAM window off,
//! page 0 and the RAM cleared.
//!
//! # Prologic DOS (Denise `speeder == 11`) and Prologic DOS Classic (`speeder == 10`)
//!
//! Both boards carry a 16 KiB ROM and the same map, read before the RAM expansion:
//!
//! | CPU address     | read                                                             |
//! |-----------------|------------------------------------------------------------------|
//! | `$A000-$B7FF`   | board ROM `$0000-$17FF`                                          |
//! | `$E000-$F7FF`   | board ROM `$2000-$37FF`                                          |
//! | `$F800-$FFFF`   | board ROM `$3800-$3FFF`, or `$1800-$1FFF` in 40-track mode       |
//! | everything else | the stock map (`$8000-$9FFF`, `$B800-$DFFF` the drive ROM)       |
//!
//! * **Prologic (the original board)** has data lines D5 and D7 of its ROM swapped, which
//!   the read undoes. A write to `$A000-$AFFF` sets the clock (`A5` set: 2 MHz), one to
//!   `$B000-$BFFF` the 40-track mode (`A5` set). The writes go on to the RAM expansion. Its
//!   cable is the standard one on VIA1 port A.
//! * **Prologic Classic** decodes `$B800-$B80F` in four registers of four bytes:
//!   `$B800` the clock (write: bit 0 clear → 2 MHz; read: the value written), `$B804`
//!   (write) the 40-track mode (bit 3 clear → on), `$B808`/`$B80C` a 6821 PIA's port B and
//!   CRB (pia.rs). The cable ends at that PIA's port B instead of VIA1: CB2 going low
//!   strobes the C64, the C64's strobe is a CB1 falling edge.
//!
//! # DolphinDOS 3 (Denise `speeder == 4`, and `5` in a 1570/1571)
//!
//! No board ROM: the DolphinDOS 3 DOS is the drive ROM (32 KiB, `$8000-$FFFF`). The board is
//! a 6821 PIA at `$5000-$5FFF` (four registers, mirrored; in a 1570/1571 over the CIA's
//! window there), whose port A takes the cable instead of VIA1 (or the 1571's CIA): CA2
//! going low strobes the C64, the C64's strobe is a CA1 falling edge. The DOS keeps data in
//! 8 KiB of drive RAM at `$6000` (`driveram 6000`).
//!
//! # Professional DOS R5/R6 1571 (Denise `speeder == 8`/`9`)
//!
//! A 1570/1571 board: the R4's GCR encoder over an 8 KiB ROM at `$6000-$7FFF`. The clock is
//! the 1571's own, the cable ends at the 1571's CIA port B (drive1571.rs).
//!
//! # ProSpeed 1571 GTI v2.0 (Denise `speeder == 13`)
//!
//! A 1570/1571 board with a 64 KiB ROM, 8 KiB of RAM and an 8520 at `$9E20-$9E2F`. The
//! 8520's port A is the control latch, its port B the cable (PC to the C64's FLAG, the
//! C64's strobe to its FLAG). While the latch holds bit 0, 1 or 7 the board shows:
//!
//! | CPU address     | read (latch bit 1 set)                | read (bit 1 clear) |
//! |-----------------|---------------------------------------|--------------------|
//! | `$8000-$9FFF`   | the board RAM                         | ROM `$0000-$1FFF`  |
//! | `$A000-$BFFF`   | ROM `$A000-$BFFF`                     | ROM `$2000-$3FFF`  |
//! | `$C000-$DFFF`   | ROM `$8000-$9FFF` (bit 7 clear), else ROM `$C000-$DFFF` | ROM `$4000-$5FFF` |
//! | `$E000-$F7FF`   | ROM `$E000-$F7FF`                     | ROM `$6000-$77FF`  |
//! | `$F800-$FFFF`   | ROM `$B800-$BFFF` (bit 0 clear, 35 tracks) or `$F800-$FFFF` | ROM `$7800-$7FFF` |
//!
//! Writes to `$8000-$9FFF` go to the RAM (the 8520's window to the 8520), shown or not.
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

/// The Turbo Trans RAM disk: 512 KiB, two halves of 256 pages of 1 KiB.
pub const TURBOTRANS_RAM_SIZE: usize = 0x80000;

/// Size of a Professional DOS board ROM. A 32 KiB image (RapiDOS Professional, Disk Demon)
/// is taken too: the R3/R4 board reads its first 16 KiB (the ROM is masked to its size).
pub const PROFDOS_ROM_SIZE: usize = 0x4000;

/// The board fitted in a drive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SpeederKind {
    #[default]
    #[serde(rename = "none")]
    None,
    /// The Professional DOS R3/R4 board (Denise "ProfDOS R3/R4 1541"): R4 on the user
    /// port, R3 with the expansion-port cartridge, also RapiDOS Professional. Checkpoints
    /// written before the rename say "profdos-r4".
    #[serde(rename = "profdos-r3r4", alias = "profdos-r4")]
    ProfDosR3R4,
    /// Datel Disk Demon (Denise "Disk Demon 1541"): the R4 board with a banked 32 KiB ROM
    /// and its own clock-control decoding.
    #[serde(rename = "diskdemon")]
    DiskDemon,
    /// Trilogic The Phantom (Denise "Phantom 1541"): 32 KiB ROM, 8 KiB RAM, a third VIA
    /// and a GCR group counter (phantom.rs).
    #[serde(rename = "phantom")]
    Phantom,
    /// SpeedDOS Expert: the Expert Add-on ROM at `$8000-$BFFF` over any SpeedDOS DOS.
    #[serde(rename = "speeddos-expert")]
    SpeedDosExpert,
    /// Utilities Unlimited SuperCard+ (Denise speeder 15): a 2 KiB ROM window at
    /// `$1000-$17FF`, in a 1541 or a 1570/1571; its RAM is the expansion at `$6000`.
    #[serde(rename = "supercard-plus")]
    SuperCardPlus,
    /// Turbo Trans (Denise speeder 12): 512 KiB of paged RAM and a 32 KiB DOS ROM, with the
    /// `turbotrans` expansion-port cartridge on the C64.
    #[serde(rename = "turbotrans")]
    TurboTrans,
    /// Prologic DOS, the original board (Denise speeder 11): 16 KiB ROM with D5/D7 swapped,
    /// 2 MHz and 40-track switches on address lines.
    #[serde(rename = "prologic")]
    Prologic,
    /// Prologic DOS Classic (Denise speeder 10): 16 KiB ROM, control registers and a 6821
    /// PIA at `$B800`, the cable on the PIA's port B.
    #[serde(rename = "prologic-classic")]
    PrologicClassic,
    /// DolphinDOS 3 (Denise speeder 4): a 6821 PIA at `$5000` with the cable on port A.
    #[serde(rename = "dolphindos-v3")]
    DolphinDos3,
    /// Professional DOS R5/R6 1571 (Denise speeder 8/9): a 1570/1571 board with the R4's GCR
    /// encoder at `$6000-$7FFF` over its 8 KiB ROM; the 1571's own 2 MHz, the cable on its CIA.
    #[serde(rename = "profdos-r5r6", alias = "profdos-r6")]
    ProfDosR5R6,
    /// ProSpeed 1571 GTI v2.0 (Denise speeder 13): a 1570/1571 board with a 64 KiB ROM and
    /// an 8520 at `$9E20` whose port A switches the ROM and port B is the cable.
    #[serde(rename = "prospeed-1571")]
    ProSpeed1571,
}

impl SpeederKind {
    pub fn name(self) -> &'static str {
        match self {
            SpeederKind::None => "none",
            SpeederKind::ProfDosR3R4 => "profdos-r3r4",
            SpeederKind::DiskDemon => "diskdemon",
            SpeederKind::Phantom => "phantom",
            SpeederKind::SpeedDosExpert => "speeddos-expert",
            SpeederKind::SuperCardPlus => "supercard-plus",
            SpeederKind::TurboTrans => "turbotrans",
            SpeederKind::Prologic => "prologic",
            SpeederKind::PrologicClassic => "prologic-classic",
            SpeederKind::DolphinDos3 => "dolphindos-v3",
            SpeederKind::ProfDosR5R6 => "profdos-r5r6",
            SpeederKind::ProSpeed1571 => "prospeed-1571",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace(['_', ' '], "-").as_str() {
            "none" | "off" | "stock" => Some(SpeederKind::None),
            "profdos-r3r4" | "profdos-r4" | "profdos" | "profdos-r3" | "rapidos-pro" | "prof-dos" | "professional-dos" | "professionaldos" => {
                Some(SpeederKind::ProfDosR3R4)
            }
            "diskdemon" | "disk-demon" => Some(SpeederKind::DiskDemon),
            "phantom" | "the-phantom" | "trilogic-phantom" => Some(SpeederKind::Phantom),
            "speeddos-expert" | "expert" | "expert-addon" | "speeddos-expert-addon" => Some(SpeederKind::SpeedDosExpert),
            "supercard-plus" | "supercard+" | "supercardplus" | "super-card-plus" | "super-card+" | "supercard" | "sc+" => {
                Some(SpeederKind::SuperCardPlus)
            }
            "turbotrans" | "turbo-trans" | "tt" => Some(SpeederKind::TurboTrans),
            "prologic" | "prologic-dos" | "prologic-original" | "prologicdos" => Some(SpeederKind::Prologic),
            "prologic-classic" | "prologic-dos-classic" | "prologicclassic" => Some(SpeederKind::PrologicClassic),
            "dolphindos-v3" | "dolphindos3" | "dolphin-dos-3" | "dolphin3" | "dd3" | "dolphindos-3" => Some(SpeederKind::DolphinDos3),
            "prospeed-1571" | "prospeed" | "prospeed-gti" | "prospeed-1571-gti" | "prospeed1571" => Some(SpeederKind::ProSpeed1571),
            "profdos-r5r6" | "profdos-r6" | "profdos-r5" | "profdos-1571" | "profdos-r6-1571" | "profdos-r5-1571" => Some(SpeederKind::ProfDosR5R6),
            _ => None,
        }
    }

    /// The board ROM sizes this kind takes (empty without a board).
    pub fn rom_sizes(self) -> &'static [usize] {
        match self {
            SpeederKind::None | SpeederKind::DolphinDos3 => &[],
            SpeederKind::ProfDosR3R4 => &[PROFDOS_ROM_SIZE, 2 * PROFDOS_ROM_SIZE],
            SpeederKind::DiskDemon => &[2 * PROFDOS_ROM_SIZE],
            SpeederKind::Phantom => &[crate::phantom::PHANTOM_ROM_SIZE],
            SpeederKind::SpeedDosExpert => &[0x1000, 0x2000, 0x4000, 0x8000],
            SpeederKind::SuperCardPlus => &[0x800, 0x1000, 0x2000],
            SpeederKind::TurboTrans => &[0x8000],
            SpeederKind::Prologic | SpeederKind::PrologicClassic => &[PROFDOS_ROM_SIZE],
            SpeederKind::ProfDosR5R6 => &[0x2000, PROFDOS_ROM_SIZE],
            SpeederKind::ProSpeed1571 => &[PROSPEED_ROM_SIZE],
        }
    }

    /// Every board name, for messages.
    pub const NAMES: &'static str = "profdos-r3r4 | diskdemon | phantom | speeddos-expert | supercard-plus | turbotrans | prologic | prologic-classic | dolphindos-v3 | profdos-r5r6 | prospeed-1571 | none";

    /// The drives a board fits: every board but ProfDOS R5/R6 and ProSpeed a 1541; the
    /// SuperCard+, DolphinDOS 3 (Denise speeder 5 is its 1571 board), ProfDOS R5/R6 and
    /// ProSpeed a 1570/1571.
    pub fn fits_1571(self) -> bool {
        matches!(
            self,
            SpeederKind::None
                | SpeederKind::SuperCardPlus
                | SpeederKind::DolphinDos3
                | SpeederKind::ProfDosR5R6
                | SpeederKind::ProSpeed1571
        )
    }

    /// See [`Self::fits_1571`].
    pub fn fits_1541(self) -> bool {
        !matches!(self, SpeederKind::ProfDosR5R6 | SpeederKind::ProSpeed1571)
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
    /// Disk Demon: the fallback ROM bank is selected (Denise `profDosFallback`).
    #[serde(default)]
    pub fallback: bool,
    /// Turbo Trans: bit 0 board ROM on, bit 1 RAM window on (Denise `turboTransVisible`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tt_visible: u8,
    /// Turbo Trans: the RAM page in the windows (Denise `turboTransPage`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tt_page: u8,
    /// Prologic: the clock register (Classic: the byte written to `$B800`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pl_clock: u8,
    /// Prologic: 40-track mode (the top ROM page switched).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pl_40: bool,
    /// Prologic Classic: the board's PIA.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pia: Option<crate::pia::Pia>,
    /// ProSpeed 1571: the control latch (the 8520's port A). Its RAM and 8520 are in the
    /// checkpoint apart ([`Speeder::prospeed_bytes`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ps_control: Option<u8>,
}

fn is_zero(v: &u8) -> bool {
    *v == 0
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
    /// Disk Demon: the fallback ROM bank (Denise `profDosFallback`).
    fallback: bool,
    /// Turbo Trans: bit 0 board ROM on, bit 1 RAM window on.
    tt_visible: u8,
    /// Turbo Trans: the RAM page in the windows.
    tt_page: u8,
    /// Turbo Trans: the 512 KiB RAM disk, while that board is fitted. Shared until written,
    /// so a cloned machine does not copy it.
    tt_ram: Option<Arc<Vec<u8>>>,
    /// Prologic: the clock register.
    pl_clock: u8,
    /// Prologic: 40-track mode.
    pl_40: bool,
    /// Prologic Classic: the board's 6821 PIA.
    pub(crate) pia: crate::pia::Pia,
    /// ProSpeed 1571: the control latch, the 8520's port A (Denise `proSpeedControl`).
    ps_control: u8,
    /// ProSpeed 1571: the board's 8520, while that board is fitted.
    ps_cia: Option<BoardCia>,
    /// ProSpeed 1571: 8 KiB of RAM at `$8000-$9FFF` (Denise's drive RAM `$8000-$9FFF`, which
    /// only this board maps in a 1571). Its DOS keeps the cable switch in it (`$9ED8`).
    ps_ram: Option<Arc<Vec<u8>>>,
}

/// A board's own CIA (`CiaCore` has no `Debug`).
#[derive(Clone)]
pub(crate) struct BoardCia(Box<crate::ciacore::CiaCore>);

impl std::fmt::Debug for BoardCia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BoardCia")
    }
}

/// ProSpeed 1571 GTI: its ROM is 64 KiB.
pub const PROSPEED_ROM_SIZE: usize = 0x10000;

/// The ProSpeed 8520's ports (Denise `ciaSpeeder.readPort` / `writePort`): port A the
/// control latch, port B the cable, PC its handshake to the C64's FLAG.
struct ProSpeedPorts<'a> {
    control: &'a mut u8,
    cable: Option<&'a mut crate::parallel::ParallelCable>,
}

impl crate::ciacore::CiaBackend for ProSpeedPorts<'_> {
    fn read_pa(&mut self, pins: &crate::ciacore::CiaPins) -> u8 {
        let c = &pins.c_cia;
        c[crate::ciacore::CIA_PRA] | !c[crate::ciacore::CIA_DDRA]
    }

    fn store_pa(&mut self, _clk: u64, byte: u8, _pins: &crate::ciacore::CiaPins) {
        *self.control = byte;
    }

    fn read_pb(&mut self, pins: &crate::ciacore::CiaPins) -> u8 {
        let c = &pins.c_cia;
        let byte = self.cable.as_deref_mut().map(|p| p.drive_read(false)).unwrap_or(0xff);
        (byte & !c[crate::ciacore::CIA_DDRB]) | (c[crate::ciacore::CIA_PRB] & c[crate::ciacore::CIA_DDRB])
    }

    fn store_pb(&mut self, _clk: u64, byte: u8, _pins: &crate::ciacore::CiaPins) {
        if let Some(p) = self.cable.as_deref_mut() {
            p.drive_write(byte, false);
        }
    }

    fn pulse_pc(&mut self, _rclk: u64, _pins: &crate::ciacore::CiaPins) {
        if let Some(p) = self.cable.as_deref_mut() {
            p.flags = p.flags.saturating_add(1);
        }
    }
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
        if kind.rom_sizes() != self.kind.rom_sizes() && kind != SpeederKind::None {
            self.rom = None;
        }
        self.kind = kind;
        if kind == SpeederKind::TurboTrans {
            self.tt_ram.get_or_insert_with(|| Arc::new(vec![0; TURBOTRANS_RAM_SIZE]));
        } else {
            self.tt_ram = None;
        }
        if kind == SpeederKind::ProSpeed1571 {
            self.ps_cia.get_or_insert_with(|| BoardCia(Box::new(crate::ciacore::CiaCore::new("ProSpeed8520"))));
            self.ps_ram.get_or_insert_with(|| Arc::new(vec![0; 0x2000]));
        } else {
            self.ps_cia = None;
            self.ps_ram = None;
        }
    }

    /// The board ROM, or `None` to fall back to the drive ROM. Refused when the size does not
    /// fit the board.
    pub fn set_rom(&mut self, rom: Option<Vec<u8>>) -> Result<(), String> {
        match rom {
            None => self.rom = None,
            Some(r) => {
                let sizes = match self.kind.rom_sizes() {
                    [] => &[PROFDOS_ROM_SIZE][..],
                    s => s,
                };
                if !sizes.contains(&r.len()) {
                    return Err(format!("a {} board ROM is {} bytes, not {}", self.kind.name(), sizes_text(sizes), r.len()));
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
        self.fallback = false;
        // Board ROM on, RAM window off, page 0 (only a Turbo Trans has the switches).
        self.tt_visible = (self.kind == SpeederKind::TurboTrans) as u8;
        self.tt_page = 0;
        self.pl_clock = 0;
        self.pl_40 = false;
        self.pia.reset();
        // ProSpeed: the 8520's port A floats high, the board's ROM on (Denise `proSpeedControl
        // = 0xff`); its clock restarts with the drive's.
        self.ps_control = 0xff;
        if let Some(BoardCia(cia)) = self.ps_cia.as_mut() {
            cia.clk = 0;
            let mut control = 0xff;
            cia.reset(&mut ProSpeedPorts { control: &mut control, cable: None });
            cia.irq_events.clear();
        }
    }

    // ── ProSpeed 1571 (Denise speeder 13) ───────────────────────────────────────

    /// The 8520 and the board ROM show while port A holds bit 0, 1 or 7 (Denise `cpuRead`).
    #[inline]
    fn ps_visible(&self) -> bool {
        self.ps_cia.is_some() && self.ps_control & 0x83 != 0
    }

    /// The board takes the cable on its 8520's port B.
    pub fn takes_cable_on_cia(&self) -> bool {
        self.kind == SpeederKind::ProSpeed1571
    }

    /// What the 8520's port B drives onto the cable (inputs pulled up).
    pub(crate) fn ps_cable_out(&self) -> u8 {
        match &self.ps_cia {
            Some(BoardCia(c)) => c.c_cia[crate::ciacore::CIA_PRB] | !c.c_cia[crate::ciacore::CIA_DDRB],
            None => 0xff,
        }
    }

    /// The C64's PC2 strobe: the 8520's FLAG, at drive clock `clk`.
    pub(crate) fn ps_flag(&mut self, clk: u64) {
        if let Some(BoardCia(cia)) = self.ps_cia.as_mut() {
            cia.clk = clk;
            cia.set_flag();
            cia.irq_events.clear();
        }
    }

    /// The 8520's alarms due by `clk` (its IRQ is not wired, as in Denise).
    pub(crate) fn ps_alarms(&mut self, clk: u64, cable: &mut crate::parallel::ParallelCable) {
        let control = &mut self.ps_control;
        if let Some(BoardCia(cia)) = self.ps_cia.as_mut() {
            if clk >= cia.next_alarm_clk() {
                cia.clk = clk;
                cia.process_alarms(&mut ProSpeedPorts { control, cable: Some(cable) }, clk);
                cia.irq_events.clear();
            }
        }
    }

    /// What a ProSpeed read shows outside its 8520, while visible: the RAM and the ROM banks
    /// (no side effects).
    fn ps_map(&self, addr: u16) -> Option<u8> {
        let c = self.ps_control;
        // The RAM at $8000-$9FFF.
        if c & 0x02 != 0 && addr & 0xe000 == 0x8000 {
            if let Some(r) = &self.ps_ram {
                return Some(r[(addr & 0x1fff) as usize]);
            }
        }
        let rom = self.rom.as_ref()?;
        let byte = |off: usize| rom[off & (rom.len() - 1)];
        if c & 0x02 != 0 {
            // Copy programs at $C000-$DFFF while bit 7 is clear.
            if addr & 0xe000 == 0xc000 && c & 0x80 == 0 {
                return Some(byte(0x8000 | (addr & 0x1fff) as usize));
            }
            // 35 or 40 tracks: the top page.
            if addr & 0xf800 == 0xf800 {
                let base = if c & 0x01 == 0 { 0x8000 + 0x3800 } else { 0x8000 + 0x7800 };
                return Some(byte(base + (addr & 0x7ff) as usize));
            }
        }
        let bank = if c & 0x02 != 0 { 0x8000 } else { 0 };
        (addr & 0x8000 != 0).then(|| byte(bank | (addr & 0x7fff) as usize))
    }

    /// A ProSpeed CPU write: the 8520 at `$9E20-$9E2F` takes it, and the RAM the rest of
    /// `$8000-$9FFF`, visible or not (Denise `cpuWrite`).
    pub(crate) fn write_157x(&mut self, addr: u16, val: u8, cable: Option<&mut crate::parallel::ParallelCable>, clk: u64) -> bool {
        if self.kind != SpeederKind::ProSpeed1571 || addr & 0xe000 != 0x8000 {
            return false;
        }
        if addr & 0xfff0 != 0x9e20 {
            if let Some(r) = self.ps_ram.as_mut() {
                Arc::make_mut(r)[(addr & 0x1fff) as usize] = val;
            }
            return true;
        }
        let control = &mut self.ps_control;
        if let Some(BoardCia(cia)) = self.ps_cia.as_mut() {
            cia.clk = clk;
            cia.store(&mut ProSpeedPorts { control, cable }, addr & 0x0f, val);
            cia.irq_events.clear();
        }
        true
    }

    /// The board's RAM and 8520 for a checkpoint, with ProSpeed fitted: 8 KiB of RAM, then
    /// the 8520 as a VICE CIA module.
    pub fn prospeed_bytes(&self, clk: u64) -> Option<Vec<u8>> {
        // The module write takes the chip mutably: write a copy.
        let mut cia = self.ps_cia.as_ref()?.0.clone();
        let mut control = self.ps_control;
        let mut out = self.ps_ram.as_deref().cloned().unwrap_or_else(|| vec![0; 0x2000]);
        cia.clk = clk;
        let mut s = crate::vice_snapshot_stream::SnapshotT::create_in_memory();
        cia.snapshot_write_module(&mut ProSpeedPorts { control: &mut control, cable: None }, &mut s);
        out.extend(s.to_bytes());
        Some(out)
    }

    /// Put the board back from [`Self::prospeed_bytes`]; `None` leaves it as reset.
    pub fn restore_prospeed(&mut self, bytes: Option<&[u8]>, clk: u64) -> Result<(), String> {
        let (Some(b), Some(BoardCia(cia))) = (bytes, self.ps_cia.as_mut()) else { return Ok(()) };
        if b.len() < 0x2000 {
            return Err("prospeed: the checkpoint's board is too short".into());
        }
        self.ps_ram = Some(Arc::new(b[..0x2000].to_vec()));
        let mut control = self.ps_control;
        cia.clk = clk;
        let mut s = crate::vice_snapshot_stream::SnapshotT::open_in_memory(&b[0x2000..]);
        cia.snapshot_read_module(&mut ProSpeedPorts { control: &mut control, cable: None }, &mut s)?;
        cia.irq_events.clear();
        Ok(())
    }

    /// The Prologic boards' ROM windows (the original's D5/D7 swap undone).
    #[inline]
    fn prologic_rom(&self, drive_rom: &[u8; 0x8000], addr: u16) -> Option<u8> {
        let off = if (addr & 0xf000) == 0xa000 || (addr & 0xf800) == 0xb000 {
            (addr & 0x1fff) as usize
        } else if (addr & 0xf000) == 0xe000 || (addr & 0xf800) == 0xf000 {
            0x2000 | (addr & 0x1fff) as usize
        } else if (addr & 0xf800) == 0xf800 {
            (if self.pl_40 { 0x1800 } else { 0x3800 }) + (addr & 0x7ff) as usize
        } else {
            return None;
        };
        let v = self.rom_byte(drive_rom, off);
        Some(if self.kind == SpeederKind::Prologic { (v & !0xa0) | ((v & 0x20) << 2) | ((v & 0x80) >> 2) } else { v })
    }

    /// The board's PIA takes the cable (Prologic Classic, DolphinDOS 3).
    pub fn has_pia(&self) -> bool {
        matches!(self.kind, SpeederKind::PrologicClassic | SpeederKind::DolphinDos3)
    }

    /// The cable is on the board PIA's port B (Prologic Classic), else port A.
    fn pia_cable_b(&self) -> bool {
        self.kind == SpeederKind::PrologicClassic
    }

    /// What the board PIA drives on the cable.
    pub(crate) fn pia_cable_out(&self) -> u8 {
        if self.pia_cable_b() {
            self.pia.iob
        } else {
            self.pia.ioa
        }
    }

    /// The board register at `addr`: Prologic Classic's four at `$B800-$B80F`, DolphinDOS 3's
    /// PIA at `$5000-$5FFF`.
    #[inline]
    fn board_reg(&self, addr: u16) -> Option<BoardReg> {
        match self.kind {
            SpeederKind::DolphinDos3 if addr & 0xf000 == 0x5000 => Some(BoardReg::Pia((addr & 3) as u8)),
            SpeederKind::PrologicClassic if addr & 0xfff0 == 0xb800 => Some(match (addr >> 2) & 3 {
                0 => BoardReg::Clock,
                1 => BoardReg::Track40,
                r => BoardReg::Pia(r as u8),
            }),
            _ => None,
        }
    }

    /// A CPU read of a board's PIA or registers ([`Self::board_reg`]), the PIA on `cable`.
    /// `None`: the rest of the map decides.
    #[inline]
    pub(crate) fn pia_io_read(&mut self, addr: u16, cable: &mut crate::parallel::ParallelCable) -> Option<u8> {
        match self.board_reg(addr)? {
            BoardReg::Clock => Some(self.pl_clock),
            BoardReg::Track40 => None,
            BoardReg::Pia(r) => {
                let port_b = self.pia_cable_b();
                Some(self.pia.read(r, &mut BoardPiaPorts { cable, port_b }))
            }
        }
    }

    /// [`Self::pia_io_read`] for the monitor: no side effects.
    pub(crate) fn pia_io_peek(&self, addr: u16, cable: &crate::parallel::ParallelCable) -> Option<u8> {
        match self.board_reg(addr)? {
            BoardReg::Clock => Some(self.pl_clock),
            BoardReg::Track40 => None,
            BoardReg::Pia(r) => {
                let mut cable = cable.clone();
                Some(self.pia.peek(r, &mut BoardPiaPorts { cable: &mut cable, port_b: self.pia_cable_b() }))
            }
        }
    }

    /// A CPU write to a board's PIA or registers. `true`: the board took it.
    pub(crate) fn pia_io_write(
        &mut self,
        addr: u16,
        val: u8,
        cable: &mut crate::parallel::ParallelCable,
        clk: u64,
        speed_changed: &mut bool,
    ) -> bool {
        let Some(reg) = self.board_reg(addr) else { return false };
        match reg {
            BoardReg::Clock => {
                self.pl_clock = val;
                *speed_changed |= self.set_fast(val & 1 == 0, clk);
            }
            BoardReg::Track40 => self.pl_40 = val & 8 == 0,
            BoardReg::Pia(r) => {
                let port_b = self.pia_cable_b();
                self.pia.write(r, val, &mut BoardPiaPorts { cable, port_b });
            }
        }
        true
    }

    /// The C64's strobe reached the board's PIA: CB1 falls on a Prologic Classic, CA1 on a
    /// DolphinDOS 3 (Denise `writeParallelHandshake`).
    pub(crate) fn pia_strobe(&mut self, cable: &mut crate::parallel::ParallelCable) {
        let port_b = self.pia_cable_b();
        let mut ports = BoardPiaPorts { cable, port_b };
        if port_b {
            self.pia.cb1_in(false, &mut ports);
        } else {
            self.pia.ca1_in(false, &mut ports);
        }
    }

    /// Power-on: the Turbo Trans RAM disk comes up cleared (Denise `Drive::power`).
    pub fn clear_ram(&mut self) {
        if let Some(r) = self.tt_ram.as_mut() {
            if r.iter().any(|&b| b != 0) {
                *r = Arc::new(vec![0; TURBOTRANS_RAM_SIZE]);
            }
        }
        if let Some(r) = self.ps_ram.as_mut() {
            if r.iter().any(|&b| b != 0) {
                *r = Arc::new(vec![0; 0x2000]);
            }
        }
    }

    /// The Turbo Trans RAM byte a window address `$6800-$77FF` shows, or `None` outside the
    /// windows or with the RAM window off.
    #[inline]
    fn tt_ram_index(&self, addr: u16) -> Option<usize> {
        if self.tt_visible & 2 == 0 {
            return None;
        }
        let half = match addr & 0xf800 {
            0x6800 => 0,
            0x7000 => 0x40000,
            _ => return None,
        };
        Some(half | (self.tt_page as usize) << 10 | (addr & 0x3ff) as usize)
    }

    /// A Turbo Trans read: the RAM windows, the board ROM's slices, the drive ROM at `$A000`
    /// with the board ROM off. `None`: the stock map (and the RAM expansion) decide.
    #[inline]
    fn tt_read(&self, drive_rom: &[u8; 0x8000], addr: u16) -> Option<u8> {
        if let Some(i) = self.tt_ram_index(addr) {
            return self.tt_ram.as_ref().map(|r| r[i]);
        }
        if self.tt_visible & 1 == 0 {
            // Denise: "disable RAM by software, avoid expand mem usage".
            return (addr & 0xe000 == 0xa000).then(|| drive_rom[(addr & 0x7fff) as usize]);
        }
        let rom = self.rom.as_ref()?;
        let slice = match addr & 0xe000 {
            0xc000 => 0,
            0x8000 => 0x4000,
            0xe000 => 0x6000,
            // `$A000` sits under the RAM expansion ([`Self::low_rom`]).
            _ => return None,
        };
        Some(rom[(slice | (addr & 0x1fff) as usize) & (rom.len() - 1)])
    }

    /// Denise `turboTransWriteControl`. `Taken`: the write goes nowhere else.
    #[inline]
    fn tt_write(&mut self, addr: u16, val: u8) -> Access {
        match addr & 0xf800 {
            0x1000 => self.tt_visible |= 1,
            0x0800 => self.tt_visible &= !1,
            0x2800 => self.tt_visible |= 2,
            0x3000 => self.tt_visible &= !2,
            0x4800 => self.tt_page = 0,
            0x5000 => self.tt_page = self.tt_page.wrapping_add(1),
            _ => {
                if let Some(i) = self.tt_ram_index(addr) {
                    if let Some(r) = self.tt_ram.as_mut() {
                        Arc::make_mut(r)[i] = val;
                    }
                    return Access::Taken;
                }
                // A bank at `$A000` takes writes only while the board ROM is on.
                if addr & 0xe000 == 0xa000 && self.tt_visible & 1 == 0 {
                    return Access::Taken;
                }
                return Access::Pass;
            }
        }
        Access::Taken
    }

    /// The Turbo Trans RAM for a checkpoint: every 1 KiB page that is not all zero, as its
    /// page number (u16, little-endian) and its bytes. `None` without that board.
    pub fn tt_ram_bytes(&self) -> Option<Vec<u8>> {
        let r = self.tt_ram.as_ref()?;
        let mut out = Vec::new();
        for (n, page) in r.chunks(0x400).enumerate() {
            if page.iter().any(|&b| b != 0) {
                out.extend_from_slice(&(n as u16).to_le_bytes());
                out.extend_from_slice(page);
            }
        }
        Some(out)
    }

    /// Put the Turbo Trans RAM back from [`Self::tt_ram_bytes`]; `None` clears it. Nothing
    /// happens without that board.
    pub fn restore_tt_ram(&mut self, bytes: Option<&[u8]>) -> Result<(), String> {
        let Some(r) = self.tt_ram.as_mut() else {
            return Ok(());
        };
        let mut ram = vec![0u8; TURBOTRANS_RAM_SIZE];
        if let Some(b) = bytes {
            if b.len() % 0x402 != 0 {
                return Err(format!("Turbo Trans RAM: {} bytes is not a run of pages", b.len()));
            }
            for rec in b.chunks(0x402) {
                let n = u16::from_le_bytes([rec[0], rec[1]]) as usize;
                if n >= TURBOTRANS_RAM_SIZE / 0x400 {
                    return Err(format!("Turbo Trans RAM: page {n} is past the 512 KiB"));
                }
                ram[n * 0x400..(n + 1) * 0x400].copy_from_slice(&rec[2..]);
            }
        }
        *r = Arc::new(ram);
        Ok(())
    }

    pub fn is_fast(&self) -> bool {
        self.fast
    }

    /// The board ROM byte at `off` (masked to the ROM), with the drive ROM's 16 KiB DOS
    /// standing in when no board ROM is loaded.
    #[inline]
    pub(crate) fn rom_byte(&self, drive_rom: &[u8; 0x8000], off: usize) -> u8 {
        match &self.rom {
            Some(r) => r[off & (r.len() - 1)],
            None => drive_rom[0x4000 | (off & 0x3fff)],
        }
    }

    /// Denise `readProfDosEncoder`: in `$7000-$7FFF` the address's nibble lines are rebuilt
    /// from the previous access's nibble — `A11` clear: `A7-A4` take the latched nibble;
    /// `A11` set: `A7-A4` take the latched nibble and `A3-A0` the address's `A7-A4`. The
    /// low nibble of the resulting address is latched.
    #[inline]
    fn encoder(&mut self, drive_rom: &[u8; 0x8000], addr: u16) -> u8 {
        let (v, latched) = self.encoder_peek(drive_rom, addr);
        if let Some(n) = latched {
            self.nibble = n;
        }
        v
    }

    /// [`Self::encoder`] without the latch: the byte, and the nibble a read would latch.
    #[inline]
    fn encoder_peek(&self, drive_rom: &[u8; 0x8000], addr: u16) -> (u8, Option<u8>) {
        let mut a = addr;
        let mut latched = None;
        if (a & 0xf000) == 0x7000 {
            let n = self.nibble as u16;
            if a & 0x0800 == 0 {
                a = (a & 0xff0f) | (n << 4);
            } else {
                a = (a & 0xff00) | (n << 4) | ((a >> 4) & 15);
            }
            latched = Some((a & 15) as u8);
        }
        let bank = if self.fallback { 0x4000 } else { 0 };
        (self.rom_byte(drive_rom, bank | (a & 0x1fff) as usize), latched)
    }

    /// The `$E000-$FFFF` window: board ROM `$2000-$3FFF`, or `$6000-$7FFF` on the Disk
    /// Demon's fallback bank.
    #[inline]
    fn top_byte(&self, drive_rom: &[u8; 0x8000], addr: u16) -> u8 {
        let bank = if self.fallback { 0x6000 } else { 0x2000 };
        self.rom_byte(drive_rom, bank | (addr & 0x1fff) as usize)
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
            SpeederKind::ProfDosR3R4 => {
                if self.auto_speed {
                    *speed_changed |= self.set_fast(addr & 0x4000 == 0, clk);
                }
                match addr & 0xe000 {
                    0x6000 => Access::Value(self.encoder(drive_rom, addr)),
                    0xe000 => Access::Value(self.top_byte(drive_rom, addr)),
                    _ => Access::Pass,
                }
            }
            SpeederKind::DiskDemon => match addr & 0xe000 {
                0x6000 => Access::Value(self.encoder(drive_rom, addr)),
                0xe000 => Access::Value(self.top_byte(drive_rom, addr)),
                _ => Access::Pass,
            },
            SpeederKind::TurboTrans => match self.tt_read(drive_rom, addr) {
                Some(v) => Access::Value(v),
                None => Access::Pass,
            },
            SpeederKind::Prologic | SpeederKind::PrologicClassic => match self.prologic_rom(drive_rom, addr) {
                Some(v) => Access::Value(v),
                None => Access::Pass,
            },
            // The drive decodes the Phantom (phantom.rs): it switches off with its VIA.
            // The Expert ROM sits under the RAM expansion ([`Self::low_rom`]).
            SpeederKind::Phantom | SpeederKind::SpeedDosExpert | SpeederKind::SuperCardPlus | SpeederKind::DolphinDos3 | SpeederKind::ProfDosR5R6 | SpeederKind::ProSpeed1571 => Access::Pass,
        }
    }

    /// A 1570/1571 board's window. ProfDOS R5/R6: the GCR encoder at `$6000-$7FFF` (Denise
    /// `cpuRead`, `DRIVE_MODE_157x`, speeder 8/9). ProSpeed: its 8520 at `$9E20-$9E2F` and
    /// its RAM and ROM banks, while visible (speeder 13).
    #[inline]
    pub(crate) fn read_157x(
        &mut self,
        drive_rom: &[u8; 0x8000],
        addr: u16,
        cable: Option<&mut crate::parallel::ParallelCable>,
        clk: u64,
    ) -> Option<u8> {
        match self.kind {
            SpeederKind::ProfDosR5R6 if addr & 0xe000 == 0x6000 => Some(self.encoder(drive_rom, addr)),
            SpeederKind::ProSpeed1571 if self.ps_visible() => {
                if addr & 0xfff0 != 0x9e20 {
                    return self.ps_map(addr);
                }
                let control = &mut self.ps_control;
                let BoardCia(cia) = self.ps_cia.as_mut()?;
                cia.clk = clk;
                let v = cia.read(&mut ProSpeedPorts { control, cable }, addr & 0x0f);
                cia.irq_events.clear();
                Some(v)
            }
            _ => None,
        }
    }

    /// The plain ROM windows, read after the RAM expansion (a bank fitted there covers
    /// them). SpeedDOS Expert: the Add-on ROM at `$8000-$BFFF`. SuperCard+: its ROM's 2 KiB
    /// window at `$1000-$17FF`. `None` elsewhere, for other boards, and without a ROM (the
    /// stock map then shows).
    #[inline]
    pub fn low_rom(&self, addr: u16) -> Option<u8> {
        match self.kind {
            SpeederKind::SpeedDosExpert if addr & 0xc000 == 0x8000 => {
                let r = self.rom.as_ref()?;
                Some(r.get((addr & 0x3fff) as usize).copied().unwrap_or(0xff))
            }
            SpeederKind::SuperCardPlus => supercard_byte(self.rom.as_deref().map(|r| &r[..]), addr),
            SpeederKind::TurboTrans if addr & 0xe000 == 0xa000 && self.tt_visible & 1 != 0 => {
                let r = self.rom.as_ref()?;
                Some(r[(0x2000 | (addr & 0x1fff) as usize) & (r.len() - 1)])
            }
            _ => None,
        }
    }

    /// The board ROM, shared (a 1570/1571 board reads the SuperCard+ ROM from it).
    pub fn rom_arc(&self) -> Option<Arc<Vec<u8>>> {
        self.rom.clone()
    }

    /// A write of `val` at `addr` (Denise `cpuWrite`, the `speeder` branches).
    #[inline]
    pub fn write(&mut self, addr: u16, val: u8, clk: u64, speed_changed: &mut bool) -> Access {
        match self.kind {
            SpeederKind::None => Access::Pass,
            SpeederKind::ProfDosR3R4 => {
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
            SpeederKind::DiskDemon => {
                // Denise `cpuWrite`, `speeder == 16`: the control, and the write goes on
                // to whatever else decodes the address.
                if (addr & 0x6800) == 0x6800 {
                    self.fallback = addr & 2 == 0;
                    *speed_changed |= self.set_fast(addr & 4 != 0, clk);
                }
                Access::Pass
            }
            SpeederKind::TurboTrans => self.tt_write(addr, val),
            // Denise `prologicControl`; the write goes on (to a RAM bank there).
            SpeederKind::Prologic => {
                match addr & 0xf000 {
                    0xa000 => {
                        self.pl_clock = (addr & 0x20 != 0) as u8;
                        *speed_changed |= self.set_fast(addr & 0x20 != 0, clk);
                    }
                    0xb000 => self.pl_40 = addr & 0x20 != 0,
                    _ => {}
                }
                Access::Pass
            }
            // `$B800` goes to [`Self::pia_io_write`] first.
            SpeederKind::PrologicClassic => Access::Pass,
            SpeederKind::Phantom | SpeederKind::SpeedDosExpert | SpeederKind::SuperCardPlus | SpeederKind::DolphinDos3 | SpeederKind::ProfDosR5R6 | SpeederKind::ProSpeed1571 => Access::Pass,
        }
    }

    /// A side-effect-free read for the monitor: the board's ROM windows (and a 1570/1571
    /// board's, from that drive's ROM), or `None`.
    pub fn peek(&self, drive_rom: &[u8; 0x8000], addr: u16) -> Option<u8> {
        match self.kind {
            SpeederKind::None => None,
            SpeederKind::ProfDosR3R4 | SpeederKind::DiskDemon => match addr & 0xe000 {
                0x6000 => Some(self.encoder_peek(drive_rom, addr).0),
                0xe000 => Some(self.top_byte(drive_rom, addr)),
                _ => None,
            },
            SpeederKind::ProfDosR5R6 => (addr & 0xe000 == 0x6000).then(|| self.encoder_peek(drive_rom, addr).0),
            SpeederKind::ProSpeed1571 if self.ps_visible() => match &self.ps_cia {
                Some(BoardCia(cia)) if addr & 0xfff0 == 0x9e20 => Some(cia.peek(addr & 0x0f)),
                _ => self.ps_map(addr),
            },
            SpeederKind::TurboTrans => self.tt_read(drive_rom, addr),
            SpeederKind::Prologic | SpeederKind::PrologicClassic => self.prologic_rom(drive_rom, addr),
            SpeederKind::Phantom | SpeederKind::SpeedDosExpert | SpeederKind::SuperCardPlus | SpeederKind::DolphinDos3 | SpeederKind::ProSpeed1571 => None,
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
            fallback: self.fallback,
            tt_visible: self.tt_visible,
            tt_page: self.tt_page,
            pl_clock: self.pl_clock,
            pl_40: self.pl_40,
            pia: self.has_pia().then_some(self.pia),
            ps_control: self.ps_cia.is_some().then_some(self.ps_control),
        }
    }

    pub fn restore_state(&mut self, s: &SpeederState, clk: u64) {
        self.nibble = s.nibble;
        self.auto_speed = s.auto_speed;
        self.fast = s.fast;
        self.half = s.half;
        self.fallback = s.fallback;
        self.tt_visible = s.tt_visible;
        self.tt_page = s.tt_page;
        self.pl_clock = s.pl_clock;
        self.pl_40 = s.pl_40;
        self.pia = s.pia.unwrap_or_default();
        self.ps_control = s.ps_control.unwrap_or(0xff);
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

    #[test]
    fn the_disk_demon_switches_bank_and_clock_on_its_own_decoding() {
        let mut s = Speeder::default();
        s.set_kind(SpeederKind::DiskDemon);
        assert!(s.set_rom(Some(vec![0; PROFDOS_ROM_SIZE])).is_err(), "the Disk Demon ROM is 32 KiB");
        let rom: Vec<u8> = (0..2 * PROFDOS_ROM_SIZE).map(|i| (i >> 8) as u8).collect();
        s.set_rom(Some(rom)).unwrap();
        let d = Box::new([0u8; 0x8000]);
        let mut ch = false;
        let top = |s: &mut Speeder, ch: &mut bool| match s.read(&d, 0xe123, 0, ch) { Access::Value(v) => v, _ => panic!() };
        // Power-on: the fast bank, 1 MHz.
        assert_eq!(top(&mut s, &mut ch), 0x21);
        // $6806 (A1 and A2 set): the fast bank at 2 MHz — the R4 board would read 1 MHz.
        assert!(matches!(s.write(0x6806, 0, 10, &mut ch), Access::Pass));
        assert!(s.is_fast() && ch);
        assert_eq!(top(&mut s, &mut ch), 0x21);
        // $6800: the fallback bank at 1 MHz; the encoder window moves with it.
        s.write(0x6800, 0, 20, &mut ch);
        assert!(!s.is_fast());
        assert_eq!(top(&mut s, &mut ch), 0x61);
        assert!(matches!(s.read(&d, 0x6123, 30, &mut ch), Access::Value(0x41)));
        // A checkpoint keeps the bank.
        let st = s.state(40);
        let mut r = Speeder::default();
        r.set_kind(SpeederKind::DiskDemon);
        r.restore_state(&st, 40);
        assert_eq!(r.state(40), st);
        // No automatic mode: an ordinary access leaves the clock alone.
        s.write(0x6804, 0, 50, &mut ch);
        assert!(s.is_fast());
        s.read(&d, 0xc000, 60, &mut ch);
        assert!(s.is_fast());
    }

    fn profdos() -> (Speeder, Box<[u8; 0x8000]>) {
        let mut s = Speeder::default();
        s.set_kind(SpeederKind::ProfDosR3R4);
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
        assert!(matches!(s.write(0x6800, 0, 10, &mut ch), Access::Taken));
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
        s.write(0x6802, 0, 50, &mut ch);
        assert!(!s.auto_speed && !s.fast);
        // $6804: A2 → forced 2 MHz.
        s.write(0x6804, 0, 60, &mut ch);
        assert!(s.fast);
        s.read(&d, 0xc000, 70, &mut ch); // automatic off: no change
        assert!(s.fast);
        // Fast 43-50 (still on from the VIA access) and 60-70: 17 cycles → 8, half carried.
        assert_eq!(s.take_credit(70), 8);
        // A write elsewhere passes.
        assert!(matches!(s.write(0x0300, 0, 71, &mut ch), Access::Pass));
    }

    #[test]
    fn state_round_trips_with_the_open_segment() {
        let (mut s, d) = profdos();
        let mut ch = false;
        s.write(0x6800, 0, 0, &mut ch);
        s.read(&d, 0x0300, 100, &mut ch);
        let st = s.state(107);
        assert_eq!(st.open_fast, 7);
        let mut t = Speeder::default();
        t.set_kind(SpeederKind::ProfDosR3R4);
        t.restore_state(&st, 107);
        assert_eq!(t.take_credit(109), s.take_credit(109));
    }

    #[test]
    fn names_parse() {
        assert_eq!(SpeederKind::parse("ProfDOS-R4"), Some(SpeederKind::ProfDosR3R4));
        assert_eq!(SpeederKind::parse("off"), Some(SpeederKind::None));
        assert_eq!(SpeederKind::parse("The Phantom"), Some(SpeederKind::Phantom));
        assert_eq!(SpeederKind::parse("SpeedDOS Expert"), Some(SpeederKind::SpeedDosExpert));
        assert_eq!(SpeederKind::parse("expert"), Some(SpeederKind::SpeedDosExpert));
        assert_eq!(SpeederKind::parse("SuperCard+"), Some(SpeederKind::SuperCardPlus));
        assert_eq!(SpeederKind::parse("super card plus"), Some(SpeederKind::SuperCardPlus));
        assert_eq!(SpeederKind::parse("Turbo Trans"), Some(SpeederKind::TurboTrans));
        assert_eq!(SpeederKind::parse("warp9"), None);
    }
}

/// A board register ([`Speeder::board_reg`]).
enum BoardReg {
    /// Prologic Classic `$B800`: the clock.
    Clock,
    /// Prologic Classic `$B804`: the 40-track mode (write only).
    Track40,
    /// A PIA register (0-3).
    Pia(u8),
}

/// A board PIA as wired to the cable: one port (B on the Prologic Classic, A on DolphinDOS 3)
/// is the cable, the same side's C2 going low strobes the C64; the other port is not
/// connected.
struct BoardPiaPorts<'a> {
    cable: &'a mut crate::parallel::ParallelCable,
    port_b: bool,
}

impl crate::pia::PiaPorts for BoardPiaPorts<'_> {
    fn read_port(&mut self, pia: &crate::pia::Pia, b: bool) -> u8 {
        let own = if b { pia.iob } else { pia.ioa };
        if b == self.port_b && self.cable.connected() {
            self.cable.value()
        } else {
            own
        }
    }

    fn write_port(&mut self, b: bool, value: u8) {
        if b == self.port_b {
            self.cable.drive_value = value;
        }
    }

    fn ca2_out(&mut self, high: bool) {
        if !self.port_b && !high && self.cable.connected() {
            self.cable.flags = self.cable.flags.saturating_add(1);
        }
    }

    fn cb2_out(&mut self, high: bool) {
        if self.port_b && !high && self.cable.connected() {
            self.cable.flags = self.cable.flags.saturating_add(1);
        }
    }
}

/// The SuperCard+ ROM's byte at `addr` in its `$1000-$17FF` window (`addr & $7FF`), or
/// `None` outside it or without a ROM.
#[inline]
pub fn supercard_byte(rom: Option<&[u8]>, addr: u16) -> Option<u8> {
    if addr & 0xf800 != 0x1000 {
        return None;
    }
    rom.map(|r| r[(addr & 0x7ff) as usize & (r.len() - 1)])
}

/// "16384 or 32768".
pub fn sizes_text(sizes: &[usize]) -> String {
    sizes.iter().map(|s| s.to_string()).collect::<Vec<_>>().join(" or ")
}
