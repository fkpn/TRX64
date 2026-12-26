//! Fast-loader cartridges on the expansion port (fork, P6) — the C64 half of a drive
//! speeder when its parallel cable runs to the expansion port instead of the user port.
//!
//! Ported from Denise (piciji/denise, GPL-3.0),
//! `emulation/libc64/expansionPort/fastloader/fastloader.cpp` and the expansion branch
//! of `System::readParallel` / `writeParallelHandshake`.
//!
//! # Professional DOS, expansion-port version (Denise `CartridgeIdProfDos`)
//!
//! * A 6522 VIA at IO2 (`$DF00-$DFFF`, registers mirrored every 16 bytes), on the C64
//!   clock, its IRQ not wired.
//! * The parallel cable on its port B: the pins are the wired-AND of the VIA's output
//!   and every cabled drive's VIA1 port A (parallel.rs, the same cable as the user-port
//!   version on the drive side).
//! * C64 → drive strobe: CB2 going low (pulse or handshake mode on an ORB write) is the
//!   drive VIA1's CB1 falling edge — what CIA2's PC2 is for the user-port version.
//! * Drive → C64 strobe: the drive's `$1801` handshake is a CB1 falling edge on the
//!   cartridge VIA — what CIA2's FLAG is for the user-port version.
//! * The cartridge's 8 KiB ROM is the KERNAL through the "HIRAM cable" (Denise's kernal
//!   jumper): EXROM and GAME stay high, so it maps nothing else. TRX64 swaps the
//!   machine's KERNAL for it while the cartridge is plugged in and puts the old one back
//!   when it comes out.
//!
//! # Turbo Trans (Denise `CartridgeIdTurboTrans`)
//!
//! The C64 half of the Turbo Trans 512 KiB RAM disk (the drive half is the `turbotrans`
//! board, drive_speeder.rs). The same VIA at IO2 and the same KERNAL swap, but the cable is
//! on its port A: CA2 going low strobes the drive VIA1's CB1, and the drive's `$1801`
//! handshake is a CA1 falling edge on the cartridge VIA. Its button pulls drive 8's NMI
//! ([`crate::Machine::fastloader_button`]), which the Turbo Trans DOS takes as "swap the
//! RAM disks".
//!
//! # Prologic DOS (Denise `CartridgeIdPrologicDos`)
//!
//! The expansion-port version of Prologic DOS: a 6821 PIA (pia.rs) at IO1, answering only
//! `$DE5C` (port A, data or DDR) and `$DE5D` (CRA). The cable is on its port A: CA2 going low
//! (a pulse or strobe on a port-A read) strobes the drive — VIA1's CB1 on the original board,
//! the board PIA's CB1 on the Classic — and the drive's strobe is a CA1 falling edge. The
//! same KERNAL swap as the others.

use crate::viacore::{self, ViaBackend, ViaContext, VIA_DDRA, VIA_DDRB, VIA_PRA, VIA_PRB};

/// Which fast-loader cartridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FastloaderKind {
    /// Professional DOS, expansion-port version (Release 3 KERNAL).
    #[serde(rename = "profdos")]
    ProfDos,
    /// Turbo Trans: the cable on port A, a button on drive 8's NMI.
    #[serde(rename = "turbotrans")]
    TurboTrans,
    /// Prologic DOS: a PIA at `$DE5C`, the cable on port A.
    #[serde(rename = "prologic")]
    Prologic,
}

impl FastloaderKind {
    pub fn name(self) -> &'static str {
        match self {
            FastloaderKind::ProfDos => "profdos",
            FastloaderKind::TurboTrans => "turbotrans",
            FastloaderKind::Prologic => "prologic",
        }
    }

    /// The cartridge answers this IO address: IO2 for the VIA cartridges, `$DE5C`/`$DE5D`
    /// for the Prologic PIA.
    pub fn decodes(self, addr: u16) -> bool {
        match self {
            FastloaderKind::Prologic => addr & 0xff00 == 0xde00 && matches!(addr & 0xff, 0x5c | 0x5d),
            _ => addr & 0xff00 == 0xdf00,
        }
    }

    /// The cable is on the VIA's port A (CA1/CA2), not port B (CB1/CB2).
    pub fn cable_on_port_a(self) -> bool {
        self == FastloaderKind::TurboTrans
    }

    /// Every cartridge name, for messages.
    pub const NAMES: &'static str = "profdos | turbotrans | prologic | none";

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace(['_', ' '], "-").as_str() {
            "profdos" | "prof-dos" | "profdos-r3" | "professional-dos" | "professionaldos" => {
                Some(FastloaderKind::ProfDos)
            }
            "turbotrans" | "turbo-trans" | "tt" => Some(FastloaderKind::TurboTrans),
            "prologic" | "prologic-dos" | "prologicdos" => Some(FastloaderKind::Prologic),
            _ => None,
        }
    }
}

/// The cartridge VIA's port hooks: the cable's port (B for Professional DOS, A for Turbo
/// Trans) reads the wired-AND with the drives, and its C2 line's falling edge is the
/// strobe to the drives. The other port has nothing on it.
struct CartViaBackend<'a> {
    /// The cabled drives' port A, wired-AND (0xff without a cabled drive).
    drives: u8,
    port_a: bool,
    /// The cable port's C2 line as the VIA last drove it.
    c2: &'a mut u32,
    c2_fell: &'a mut bool,
}

impl CartViaBackend<'_> {
    fn pins(&self, ctx: &ViaContext, pr: usize, ddr: usize, cable: bool) -> u8 {
        let d = ctx.via[ddr];
        let out = ctx.via[pr] | !d;
        let pins = if cable { out & self.drives } else { out };
        (ctx.via[pr] & d) | (pins & !d)
    }

    fn c2(&mut self, state: u32) {
        if *self.c2 != 0 && state == 0 {
            *self.c2_fell = true;
        }
        *self.c2 = state;
    }
}

impl ViaBackend for CartViaBackend<'_> {
    fn read_pra(&mut self, ctx: &ViaContext, _addr: usize) -> Option<u8> {
        Some(self.pins(ctx, VIA_PRA, VIA_DDRA, self.port_a))
    }

    fn read_prb(&mut self, ctx: &ViaContext) -> Option<u8> {
        Some(self.pins(ctx, VIA_PRB, VIA_DDRB, !self.port_a))
    }

    fn set_ca2(&mut self, _ctx: &ViaContext, state: u32) {
        if self.port_a {
            self.c2(state);
        }
    }

    fn set_cb2(&mut self, _ctx: &ViaContext, state: u32, _offset: u64) {
        if !self.port_a {
            self.c2(state);
        }
    }
}

/// The Prologic cartridge's PIA as wired: port A is the cable, CA2's fall the strobe.
struct CartPiaPorts<'a> {
    drives: u8,
    ca2_fell: &'a mut bool,
}

impl crate::pia::PiaPorts for CartPiaPorts<'_> {
    fn read_port(&mut self, pia: &crate::pia::Pia, b: bool) -> u8 {
        if b {
            pia.iob
        } else {
            pia.ioa & self.drives
        }
    }

    fn ca2_out(&mut self, high: bool) {
        if !high {
            *self.ca2_fell = true;
        }
    }
}

/// A fast-loader cartridge in the expansion port.
#[derive(Clone)]
pub struct FastloaderCart {
    pub kind: FastloaderKind,
    via: ViaContext,
    /// The Prologic cartridge's PIA (unused by the VIA cartridges).
    pia: crate::pia::Pia,
    /// The cable port's C2 line (CB2, or CA2 on a Turbo Trans) as the VIA last drove it
    /// (high at reset).
    cb2: u32,
    /// That line fell since the drives last took the strobe.
    cb2_fell: bool,
    /// The KERNAL the cartridge stands in for, put back when it comes out.
    pub(crate) saved_kernal: Box<[u8; 0x2000]>,
    /// The cartridge ROM's file name, for reports.
    pub rom_name: String,
}

/// The VIA module name inside a checkpoint's cartridge blob.
const VIA_MODULE: &str = "FASTLOADERVIA";

impl FastloaderCart {
    pub(crate) fn new(kind: FastloaderKind, saved_kernal: Box<[u8; 0x2000]>, rom_name: String, clk: u64) -> Self {
        let mut via = ViaContext::new();
        via.myname = Some("FastloaderVia".to_string());
        via.my_module_name = Some(VIA_MODULE.to_string());
        viacore::viacore_setup_context(&mut via);
        via.irq_line = 0;
        via.int_num = 0;
        viacore::viacore_init(&mut via);
        let mut c = Self { kind, via, pia: crate::pia::Pia::default(), cb2: 1, cb2_fell: false, saved_kernal, rom_name };
        c.reset(clk);
        c
    }

    fn with_backend<R>(&mut self, drives: u8, f: impl FnOnce(&mut ViaContext, &mut CartViaBackend) -> R) -> R {
        let port_a = self.kind.cable_on_port_a();
        let mut b = CartViaBackend { drives, port_a, c2: &mut self.cb2, c2_fell: &mut self.cb2_fell };
        f(&mut self.via, &mut b)
    }

    fn with_pia<R>(&mut self, drives: u8, f: impl FnOnce(&mut crate::pia::Pia, &mut CartPiaPorts) -> R) -> R {
        let mut p = CartPiaPorts { drives, ca2_fell: &mut self.cb2_fell };
        f(&mut self.pia, &mut p)
    }

    fn is_pia(&self) -> bool {
        self.kind == FastloaderKind::Prologic
    }

    /// The cartridge answers this IO address.
    pub fn decodes(&self, addr: u16) -> bool {
        self.kind.decodes(addr)
    }

    /// The expansion port's RESET (C64 power-on, reset): the VIA through its reset.
    pub fn reset(&mut self, clk: u64) {
        self.via.clk = clk;
        self.cb2 = 1;
        self.cb2_fell = false;
        self.pia.reset();
        self.with_backend(0xff, |ctx, b| viacore::viacore_reset(ctx, b));
    }

    /// The VIA's timers and flags up to `clk`.
    fn sync(&mut self, clk: u64, drives: u8) {
        self.via.clk = clk;
        self.with_backend(drives, |ctx, b| viacore::run_pending_alarms(ctx, b, clk, 0));
    }

    /// A CPU read of IO2. `drives` is the cable's drive side now.
    pub fn read(&mut self, addr: u16, clk: u64, drives: u8) -> u8 {
        if self.is_pia() {
            return self.with_pia(drives, |p, o| p.read((addr & 1) as u8, o));
        }
        self.sync(clk, drives);
        self.with_backend(drives, |ctx, b| viacore::viacore_read(ctx, b, addr & 0x0f))
    }

    /// A CPU write to IO2.
    pub fn write(&mut self, addr: u16, value: u8, clk: u64, drives: u8) {
        if self.is_pia() {
            return self.with_pia(drives, |p, o| p.write((addr & 1) as u8, value, o));
        }
        self.sync(clk, drives);
        self.with_backend(drives, |ctx, b| viacore::viacore_store(ctx, b, addr & 0x0f, value));
    }

    /// The monitor's view of a register: no side effects.
    pub fn peek(&self, addr: u16) -> u8 {
        if self.is_pia() {
            return self.pia.peek((addr & 1) as u8, &mut crate::pia::NoPorts);
        }
        viacore::viacore_peek_no_hooks(&self.via, addr & 0x0f)
    }

    /// What the cartridge puts on the cable: the cable port's outputs, inputs high.
    pub fn cable_out(&self) -> u8 {
        if self.is_pia() {
            return self.pia.ioa;
        }
        let (pr, ddr) = if self.kind.cable_on_port_a() { (VIA_PRA, VIA_DDRA) } else { (VIA_PRB, VIA_DDRB) };
        self.via.via[pr] | !self.via.via[ddr]
    }

    /// The cable port's C2 fell since the last call: the drives take a CB1 strobe.
    pub fn take_strobe(&mut self) -> bool {
        std::mem::take(&mut self.cb2_fell)
    }

    /// A drive's `$1801` handshake reached the cartridge: CB1 (CA1 on a Turbo Trans) falls
    /// at `clk`.
    pub fn drive_strobe(&mut self, clk: u64, drives: u8) {
        if self.is_pia() {
            return self.with_pia(drives, |p, o| p.ca1_in(false, o));
        }
        self.sync(clk, drives);
        let line = if self.kind.cable_on_port_a() { viacore::VIA_SIG_CA1 } else { viacore::VIA_SIG_CB1 };
        self.with_backend(drives, |ctx, b| viacore::viacore_signal(ctx, b, line, viacore::VIA_SIG_FALL));
    }

    /// The VIA's state for a checkpoint (a VICE-format VIA module).
    pub fn snapshot(&mut self, clk: u64) -> Vec<u8> {
        if self.is_pia() {
            return serde_json::to_vec(&self.pia).unwrap_or_default();
        }
        self.sync(clk, 0xff);
        let mut s = crate::vice_snapshot_stream::SnapshotT::create_in_memory();
        self.with_backend(0xff, |ctx, b| viacore::viacore_snapshot_write_module(ctx, b, &mut s));
        let mut out = s.to_bytes();
        out.push(self.cb2 as u8);
        out
    }

    /// Put the VIA back from [`Self::snapshot`].
    pub fn restore(&mut self, blob: &[u8], clk: u64) -> Result<(), String> {
        if self.is_pia() {
            self.pia = serde_json::from_slice(blob).map_err(|e| format!("fastloader: the cartridge PIA did not restore: {e}"))?;
            self.cb2_fell = false;
            return Ok(());
        }
        let (body, cb2) = blob.split_at(blob.len().saturating_sub(1));
        self.via.clk = clk;
        let mut s = crate::vice_snapshot_stream::SnapshotT::open_in_memory(body);
        let rc = self.with_backend(0xff, |ctx, b| viacore::viacore_snapshot_read_module(ctx, b, &mut s));
        if rc < 0 {
            return Err("fastloader: the cartridge VIA module did not restore".into());
        }
        self.cb2 = cb2.first().copied().unwrap_or(1) as u32;
        self.cb2_fell = false;
        Ok(())
    }
}

/// The C64 side of the cable: the cartridge's cable port when one is in, else CIA2's port B.
#[inline]
pub(crate) fn c64_cable_out(cart: &Option<FastloaderCart>, cia2_pb: u8) -> u8 {
    match cart {
        Some(c) => c.cable_out(),
        None => cia2_pb,
    }
}
