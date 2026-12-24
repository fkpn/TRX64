//! Trilogic "The Phantom" 1541 drive board (fork, P6; Denise `speeder == 17`, from the
//! Phantom patch for Denise, `emulation/libc64/disk/drive/phantom.cpp`).
//!
//! Hardware, after the reproduction schematic (github.com/COREi64/The-Phantom, Drive Board
//! V06), as the patch models it:
//!
//! * 32 KiB EPROM (27256) at `$8000-$FFFF` — Denise's "Expanded" firmware slot.
//! * SRAM in the `$4000-$7FFF` window, where the 1541 board is deselected. The 8 KiB 6264
//!   has A13 as CS2, so only `$6000-$7FFF` is populated; `$4000-$5FFF` is open bus.
//! * A third 6522 (U10) at `$1A00-$1BFF` (A9 splits it from VIA1 at `$1800-$19FF`).
//! * Its own GCR read path, clocked by the read circuit: U8 (74LS164) holds the last 8
//!   bits read (U10 port A, live), U9 bits 9/10 (PB1/PB2). U5 (74LS193) counts the bits
//!   of a group, loaded with 8 (8-bit groups) or 6 (10-bit groups) by VIA1 CB2; it is
//!   reloaded at the end of a SYNC mark when PB7 enables the strobe and held clear while
//!   PB3 is high. Its carry pulses U10 CA1 and CB1 (which latch the ports), the 6502's SO
//!   pin (BVC loops) and PB6 (timer 2 counts groups).
//! * U10 PB4 reads the raw write-protect sensor, PB5 low (as an output) switches the
//!   whole board off — ROM, RAM and VIA deselected, the stock 1541 runs — and CA2 low
//!   pulls the 1541's write-protect input low.
//!
//! In TRX64 the counter runs in the rotation's bit loops ([`PhantomGcr::bit`]); what it
//! did is handed to U10 when the CPU next touches it (the drive's `phantom_sync`), as
//! the read circuit's own state is: the Phantom ROM polls U10's flags and waits on SO
//! with interrupts off, so nothing it can see comes late. U10's IRQ is wired to the
//! drive CPU as in Denise, but only as up to date as that last touch.

use crate::viacore::{self, ViaBackend, ViaContext, Via2Irq, VIA_ACR, VIA_DDRB, VIA_PCR, VIA_PRB};

/// Size of the Phantom EPROM.
pub const PHANTOM_ROM_SIZE: usize = 0x8000;

/// The board's GCR group counter, in the rotation's bit loops. Its inputs are set from
/// U10 and VIA1 whenever the CPU writes them; its outputs wait for the next sync.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhantomGcr {
    /// U5, the 74LS193.
    pub counter: u8,
    /// The carry went low at the last bit; it returns high at the next.
    pub carry: bool,
    /// The read shifter held a SYNC at the last bit.
    pub sync: bool,
    // ── inputs ──
    /// U10 PB3 high: the counter is held clear.
    #[serde(skip)]
    pub clear: bool,
    /// U10 PB7 high: the end of a SYNC reloads the counter.
    #[serde(skip)]
    pub strobe_enable: bool,
    /// The load value: 8 (8-bit groups, VIA1 CB2 high) or 6 (10-bit groups).
    #[serde(skip)]
    pub load: u8,
    /// U10 CA2 low: the override pulls the 1541's write-protect sense line low.
    #[serde(skip)]
    pub wps_override: bool,
    // ── outputs, not yet handed to U10 ──
    /// PB6 pulses (group carries and the 1541's own byte-ready SO).
    pub pulses: u32,
    /// Carries (CA1/CB1 falling edges).
    pub carries: u32,
    /// The read shifter at the last carry (what CA1/CB1 latch).
    pub latch: u16,
}

impl PhantomGcr {
    /// A bit shifted into the read shifter (`rb`, the 10 bits last read; Denise
    /// `phantomBit`). `sync_now`: the shifter holds a SYNC in read mode. Returns whether
    /// the carry fell, which pulls the 6502's SO.
    #[inline]
    pub fn bit(&mut self, rb: u32, sync_now: bool) -> bool {
        self.carry = false;
        let strobe = self.sync && !sync_now && self.strobe_enable;
        self.sync = sync_now;
        if self.clear {
            self.counter = 0;
            return false;
        }
        let load = self.load;
        // LOAD is asynchronous: QC and QD both low reloads at once.
        if self.counter & 0xc == 0 {
            self.counter = load;
        }
        self.counter = (self.counter + 1) & 0xf;
        if self.counter & 0xc == 0 {
            self.counter = load;
        }
        if strobe {
            self.counter = load;
        }
        if self.counter == 15 {
            self.carry = true;
            self.carries += 1;
            self.pulses += 1;
            self.latch = rb as u16;
            return true;
        }
        false
    }
}

/// U10's port pins: the read shifter `rb` and the raw write-protect sensor (`wps` = 0x10
/// when writable).
#[inline]
fn port_a_pins(rb: u16) -> u8 {
    rb as u8
}

#[inline]
fn port_b_pins(rb: u16, wps: u8) -> u8 {
    let mut v = ((rb >> 6) & 1) as u8; // PB0 = PA6
    v |= (((rb >> 8) & 1) as u8) << 1; // PB1 = U9 Qa
    v |= (((rb >> 9) & 1) as u8) << 2; // PB2 = U9 Qb
    v | 0x08 | (wps & 0x10) | 0x20 | 0x40 | 0x80 // PB3, PB5-PB7 pulled high
}

/// U10's port hooks.
struct PhantomViaBackend<'a> {
    /// The read shifter now.
    rb: u16,
    /// The shifter at the last CA1/CB1 latch.
    latch: u16,
    wps: u8,
    irq: &'a mut Via2Irq,
}

impl ViaBackend for PhantomViaBackend<'_> {
    fn read_pra(&mut self, ctx: &ViaContext, _addr: usize) -> Option<u8> {
        let rb = if ctx.via[VIA_ACR] & viacore::VIA_ACR_PA_LATCH != 0 { self.latch } else { self.rb };
        Some(port_a_pins(rb))
    }

    fn read_prb(&mut self, ctx: &ViaContext) -> Option<u8> {
        let rb = if ctx.via[VIA_ACR] & viacore::VIA_ACR_PB_LATCH != 0 { self.latch } else { self.rb };
        Some(port_b_pins(rb, self.wps))
    }

    fn set_int(&mut self, _ctx: &ViaContext, _int_num: u32, value: u32, rclk: u64) {
        self.irq.set(value != 0, rclk);
    }

    fn restore_int(&mut self, _ctx: &ViaContext, _int_num: u32, value: u32) {
        self.irq.active = value != 0;
    }
}

/// The VIA module name inside a checkpoint's Phantom blob.
const VIA_MODULE: &str = "PHANTOMVIA";

/// The board's chips: U10, the SRAM, and the CA1/CB1 line state.
#[derive(Clone)]
pub struct PhantomBoard {
    pub via: ViaContext,
    pub irq: Via2Irq,
    pub ram: Box<[u8; 0x2000]>,
    /// The read shifter at the last latch.
    latch: u16,
    /// CB1 as U10 last saw it (low from a carry until the next bit).
    cb1_low: bool,
}

impl PhantomBoard {
    pub fn new(clk: u64) -> Self {
        let mut via = ViaContext::new();
        via.myname = Some("PhantomVia".to_string());
        via.my_module_name = Some(VIA_MODULE.to_string());
        viacore::viacore_setup_context(&mut via);
        via.irq_line = 2;
        via.int_num = 2;
        viacore::viacore_init(&mut via);
        let mut b = Self { via, irq: Via2Irq::new(), ram: Box::new([0; 0x2000]), latch: 0, cb1_low: false };
        b.reset(clk);
        b
    }

    fn with_backend<R>(&mut self, rb: u16, wps: u8, f: impl FnOnce(&mut ViaContext, &mut PhantomViaBackend) -> R) -> R {
        let mut be = PhantomViaBackend { rb, latch: self.latch, wps, irq: &mut self.irq };
        f(&mut self.via, &mut be)
    }

    /// The drive's reset: U10 through its reset (all lines inputs, so the board is on and
    /// the counter held clear). The SRAM keeps its bytes.
    pub fn reset(&mut self, clk: u64) {
        self.via.clk = clk;
        self.irq = Via2Irq::new();
        self.latch = 0;
        self.cb1_low = false;
        self.with_backend(0, 0x10, |ctx, b| viacore::viacore_reset(ctx, b));
    }

    /// Power-on: the reset, and the SRAM cleared.
    pub fn power_on(&mut self, clk: u64) {
        self.ram.fill(0);
        self.reset(clk);
    }

    /// PB5 low as an output switches the board off (Denise `phantomEnabled`).
    #[inline]
    pub fn enabled(&self) -> bool {
        let ddrb = self.via.via[VIA_DDRB];
        let prb = self.via.via[VIA_PRB];
        !((ddrb & 0x20) != 0 && (prb & 0x20) == 0)
    }

    /// A U10 port B line as the counter sees it: an input floats high.
    #[inline]
    fn pb_out(&self, mask: u8) -> bool {
        if self.via.via[VIA_DDRB] & mask != 0 {
            self.via.via[VIA_PRB] & mask != 0
        } else {
            true
        }
    }

    /// The counter's inputs from U10 and VIA1 (VIA1 CB2: low = 10-bit groups).
    pub fn inputs(&self, via1: &ViaContext, g: &mut PhantomGcr) {
        g.clear = self.pb_out(0x08);
        g.strobe_enable = self.pb_out(0x80);
        // In the manual output modes the line is PCR's bit itself; VICE's VIA snapshot
        // restores `cb2_out_state` high whatever it was (its CABSTATE byte ORs the input
        // state into the same bit), so the PCR is the one to trust there.
        let pcr1 = via1.via[VIA_PCR];
        let cb2 = match pcr1 & 0xe0 {
            0xc0 => false,
            0xe0 => true,
            m if m & 0x80 != 0 => via1.cb2_out_state,
            _ => true,
        };
        g.load = if cb2 { 8 } else { 6 };
        let pcr3 = self.via.via[VIA_PCR];
        let ca2 = match pcr3 & 0x0e {
            0x0c => false,
            0x0e => true,
            m if m & 0x08 != 0 => self.via.ca2_out_state,
            _ => true,
        };
        g.wps_override = !ca2;
    }

    /// Hand U10 what the counter did since the last sync, at `clk`.
    pub fn take(&mut self, g: &mut PhantomGcr, rb: u16, wps: u8, clk: u64) {
        self.via.clk = clk;
        let carries = std::mem::take(&mut g.carries);
        let pulses = std::mem::take(&mut g.pulses);
        let latch = g.latch;
        let carry_low = g.carry;
        let mut cb1_low = self.cb1_low;
        let mut new_latch = self.latch;
        self.with_backend(rb, wps, |ctx, b| {
            viacore::run_pending_alarms(ctx, b, clk, 0);
            if carries > 0 {
                b.latch = latch;
                new_latch = latch;
                if cb1_low {
                    viacore::viacore_set_cb1(ctx, b, 1);
                }
                viacore::viacore_signal(ctx, b, viacore::VIA_SIG_CA1, viacore::VIA_SIG_FALL);
                viacore::viacore_set_cb1(ctx, b, 0);
                cb1_low = true;
            }
            if cb1_low && !carry_low {
                viacore::viacore_set_cb1(ctx, b, 1);
                cb1_low = false;
            }
            viacore::viacore_pb6_pulses(ctx, b, pulses);
        });
        self.latch = new_latch;
        self.cb1_low = cb1_low;
    }

    /// U10's timers up to `clk` (its alarms; the IRQ line follows).
    pub fn run_alarms(&mut self, rb: u16, wps: u8, clk: u64) {
        self.via.clk = clk;
        self.with_backend(rb, wps, |ctx, b| viacore::run_pending_alarms(ctx, b, clk, 0));
    }

    pub fn read(&mut self, addr: u16, rb: u16, wps: u8) -> u8 {
        self.with_backend(rb, wps, |ctx, b| viacore::viacore_read(ctx, b, addr & 0x0f))
    }

    pub fn write(&mut self, addr: u16, value: u8, rb: u16, wps: u8) {
        self.with_backend(rb, wps, |ctx, b| viacore::viacore_store(ctx, b, addr & 0x0f, value));
    }

    /// The monitor's view of a register: no side effects.
    pub fn peek(&self, addr: u16) -> u8 {
        viacore::viacore_peek_no_hooks(&self.via, addr & 0x0f)
    }

    /// The board for a checkpoint: SRAM, the counter, the latch, then U10 as a VICE VIA
    /// module.
    pub fn snapshot(&self, g: &PhantomGcr, clk: u64) -> Vec<u8> {
        let mut c = self.clone();
        c.via.clk = clk;
        let mut out = c.ram.to_vec();
        out.push(g.counter);
        out.push(g.carry as u8 | (g.sync as u8) << 1 | (c.cb1_low as u8) << 2);
        out.extend_from_slice(&g.pulses.to_le_bytes());
        out.extend_from_slice(&g.carries.to_le_bytes());
        out.extend_from_slice(&g.latch.to_le_bytes());
        out.extend_from_slice(&c.latch.to_le_bytes());
        let mut s = crate::vice_snapshot_stream::SnapshotT::create_in_memory();
        c.with_backend(0, 0x10, |ctx, b| viacore::viacore_snapshot_write_module(ctx, b, &mut s));
        out.extend_from_slice(&s.to_bytes());
        out
    }

    /// Put the board back from [`Self::snapshot`].
    pub fn restore(&mut self, blob: &[u8], g: &mut PhantomGcr, clk: u64) -> Result<(), String> {
        const HEAD: usize = 0x2000 + 2 + 4 + 4 + 2 + 2;
        if blob.len() < HEAD {
            return Err(format!("phantom: {} bytes, too short for the board", blob.len()));
        }
        self.ram.copy_from_slice(&blob[..0x2000]);
        let h = &blob[0x2000..HEAD];
        g.counter = h[0];
        g.carry = h[1] & 1 != 0;
        g.sync = h[1] & 2 != 0;
        self.cb1_low = h[1] & 4 != 0;
        g.pulses = u32::from_le_bytes(h[2..6].try_into().unwrap());
        g.carries = u32::from_le_bytes(h[6..10].try_into().unwrap());
        g.latch = u16::from_le_bytes(h[10..12].try_into().unwrap());
        self.latch = u16::from_le_bytes(h[12..14].try_into().unwrap());
        self.via.clk = clk;
        let mut s = crate::vice_snapshot_stream::SnapshotT::open_in_memory(&blob[HEAD..]);
        let rc = self.with_backend(0, 0x10, |ctx, b| viacore::viacore_snapshot_read_module(ctx, b, &mut s));
        if rc < 0 {
            return Err("phantom: the board VIA module did not restore".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counting(load: u8) -> PhantomGcr {
        PhantomGcr { load, strobe_enable: true, ..Default::default() }
    }

    #[test]
    fn the_counter_carries_every_8_or_10_bits_and_a_sync_restarts_it() {
        for (load, period) in [(8u8, 8usize), (6, 10)] {
            let mut g = counting(load);
            let carries: Vec<usize> = (0..60).filter(|_| g.bit(0, false)).collect();
            let gaps: Vec<usize> = carries.windows(2).map(|w| w[1] - w[0]).collect();
            assert!(gaps.iter().all(|&d| d == period), "load {load}: {gaps:?}");
            assert_eq!(g.carries as usize, carries.len());
            // A SYNC, then its end: the group starts at the first bit after it.
            let mut g = counting(load);
            for _ in 0..3 {
                g.bit(0x3ff, true);
            }
            let first = (1..=20).find(|_| g.bit(0x155, false)).unwrap();
            assert_eq!(first, period, "load {load}: the bit that ends the SYNC is the group's first");
        }
        // Held clear: no carries.
        let mut g = PhantomGcr { clear: true, ..counting(8) };
        assert!((0..40).all(|_| !g.bit(0, false)));
    }

    #[test]
    fn pb5_low_switches_the_board_off_and_ca1_latches_port_a() {
        let mut b = PhantomBoard::new(0);
        assert!(b.enabled(), "all inputs after reset: on");
        b.write(2, 0x20, 0, 0x10); // DDRB: PB5 out
        b.write(0, 0x00, 0, 0x10); // PB5 low
        assert!(!b.enabled());
        b.write(0, 0x20, 0, 0x10);
        assert!(b.enabled());

        b.write(0x0b, 0x01, 0, 0x10); // ACR: latch port A
        let mut g = counting(8);
        g.latch = 0x2a5;
        g.carries = 1;
        b.take(&mut g, 0x2a5, 0x10, 100);
        assert_eq!(b.peek(0x0d) & 0x02, 0x02, "CA1 flag");
        assert_eq!(b.read(1, 0x0ff, 0x10), 0xa5, "port A reads the latched shifter");
        b.write(0x0b, 0x00, 0, 0x10);
        assert_eq!(b.read(1, 0x0ff, 0x10), 0xff, "unlatched: live");
    }

    #[test]
    fn timer_2_counts_pb6_pulses_and_flags_at_zero() {
        let mut b = PhantomBoard::new(0);
        b.write(0x0b, 0x20, 0, 0x10); // ACR: T2 counts PB6
        b.write(0x08, 3, 0, 0x10);
        b.write(0x09, 0, 0, 0x10); // T2 = 3
        let mut g = counting(8);
        g.pulses = 2;
        b.take(&mut g, 0, 0x10, 10);
        assert_eq!(b.peek(0x08), 1);
        assert_eq!(b.peek(0x0d) & 0x20, 0);
        g.pulses = 1;
        b.take(&mut g, 0, 0x10, 20);
        assert_eq!(b.peek(0x08), 0);
        assert_eq!(b.peek(0x0d) & 0x20, 0x20, "T2 flag at zero");
    }
}
