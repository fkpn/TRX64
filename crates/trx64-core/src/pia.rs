//! pia.rs — the Motorola MC6821 PIA (fork, P6), as the Prologic DOS Classic and DolphinDOS 3
//! drive boards and the Prologic expansion-port cartridge use it.
//!
//! Ported from Denise (piciji/denise, GPL-3.0), `emulation/tools/pia.cpp`. The chip has
//! four registers (`RS1 RS0`): 0 port A data or DDR (CRA bit 2 picks), 1 CRA, 2 port B
//! data or DDR (CRB bit 2), 3 CRB. Control register bits: 0 C1 interrupt enable, 1 C1
//! active edge (set: rising), 2 data (set) / DDR (clear), 3-5 C2 mode, 6 C2 flag, 7 C1 flag.
//! C2 as an output (bit 5 set): bits 4-3 `11` high, `10` low, `00` the strobe (A: low on a
//! port-A read until CA1's active edge; B: low on a port-B write until CB1's), `01` the
//! pulse (low for that access only).
//!
//! What the board wires up comes through [`PiaPorts`]: the port pins as the outside drives
//! them, and the C2 outputs' transitions. The IRQ outputs are not wired on either board,
//! so the flags are kept but raise nothing.

/// The PIA's registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pia {
    pub cra: u8,
    pub crb: u8,
    pub data_a: u8,
    pub data_b: u8,
    pub ddr_a: u8,
    pub ddr_b: u8,
    /// The port pins as the PIA drives them: data on outputs, high on inputs.
    pub ioa: u8,
    pub iob: u8,
    pub ca2: bool,
    pub cb2: bool,
}

/// The outside of the chip.
pub trait PiaPorts {
    /// The pins of port A or B (`b`) as the outside sees them, the PIA's own drive included
    /// (`ioa` / `iob` when nothing else pulls them).
    fn read_port(&mut self, pia: &Pia, b: bool) -> u8;
    /// CA2 changed to `high`.
    fn ca2_out(&mut self, _high: bool) {}
    /// CB2 changed to `high`.
    fn cb2_out(&mut self, _high: bool) {}
    /// Port A or B's output pins changed (`ioa` / `iob`).
    fn write_port(&mut self, _b: bool, _value: u8) {}
}

/// Nothing outside: the pins read what the PIA drives.
pub struct NoPorts;

impl PiaPorts for NoPorts {
    fn read_port(&mut self, pia: &Pia, b: bool) -> u8 {
        if b {
            pia.iob
        } else {
            pia.ioa
        }
    }
}

impl Default for Pia {
    fn default() -> Self {
        let mut p = Pia { cra: 0, crb: 0, data_a: 0, data_b: 0, ddr_a: 0, ddr_b: 0, ioa: 0xff, iob: 0xff, ca2: true, cb2: true };
        p.reset();
        p
    }
}

impl Pia {
    /// RESET: everything zero, the ports inputs (pins high), C2 high.
    pub fn reset(&mut self) {
        self.cra = 0;
        self.crb = 0;
        self.data_a = 0;
        self.data_b = 0;
        self.ddr_a = 0;
        self.ddr_b = 0;
        self.ca2 = true;
        self.cb2 = true;
        self.ioa = 0xff;
        self.iob = 0xff;
    }

    fn set_ca2(&mut self, high: bool, ports: &mut dyn PiaPorts) {
        if self.ca2 != high {
            self.ca2 = high;
            ports.ca2_out(high);
        }
    }

    fn set_cb2(&mut self, high: bool, ports: &mut dyn PiaPorts) {
        if self.cb2 != high {
            self.cb2 = high;
            ports.cb2_out(high);
        }
    }

    /// An edge on CA1 (`rising` or falling). The active one sets the flag and ends a read
    /// strobe on CA2.
    pub fn ca1_in(&mut self, rising: bool, ports: &mut dyn PiaPorts) {
        if rising != (self.cra & 2 != 0) {
            return;
        }
        if self.cra & 0x38 == 0x20 {
            self.set_ca2(true, ports);
        }
        self.cra |= 0x80;
    }

    /// An edge on CB1. The active one sets the flag and ends a write strobe on CB2.
    pub fn cb1_in(&mut self, rising: bool, ports: &mut dyn PiaPorts) {
        if rising != (self.crb & 2 != 0) {
            return;
        }
        if self.crb & 0x38 == 0x20 {
            self.set_cb2(true, ports);
        }
        self.crb |= 0x80;
    }

    /// A CPU read of register `reg & 3`.
    pub fn read(&mut self, reg: u8, ports: &mut dyn PiaPorts) -> u8 {
        if reg & 2 != 0 {
            if reg & 1 != 0 {
                return self.crb;
            }
            if self.crb & 4 != 0 {
                let pins = ports.read_port(self, true);
                self.crb &= !0xc0;
                return (pins & !self.ddr_b) | (self.data_b & self.ddr_b);
            }
            return self.ddr_b;
        }
        if reg & 1 != 0 {
            return self.cra;
        }
        if self.cra & 4 != 0 {
            let strobe = self.cra & 0x30 == 0x20;
            if strobe {
                self.set_ca2(false, ports);
            }
            let pins = ports.read_port(self, false);
            let out = (pins & !self.ddr_a) | (self.data_a & self.ddr_a);
            if strobe && self.cra & 8 != 0 {
                self.set_ca2(true, ports);
            }
            self.cra &= !0xc0;
            return out;
        }
        self.ddr_a
    }

    /// The monitor's view of a register: no side effects.
    pub fn peek(&self, reg: u8, ports: &mut dyn PiaPorts) -> u8 {
        if reg & 2 != 0 {
            if reg & 1 != 0 {
                return self.crb;
            }
            if self.crb & 4 != 0 {
                return (ports.read_port(self, true) & !self.ddr_b) | (self.data_b & self.ddr_b);
            }
            return self.ddr_b;
        }
        if reg & 1 != 0 {
            return self.cra;
        }
        if self.cra & 4 != 0 {
            return (ports.read_port(self, false) & !self.ddr_a) | (self.data_a & self.ddr_a);
        }
        self.ddr_a
    }

    /// A CPU write of `value` to register `reg & 3`.
    pub fn write(&mut self, reg: u8, value: u8, ports: &mut dyn PiaPorts) {
        if reg & 2 != 0 {
            if reg & 1 != 0 {
                self.crb = (self.crb & 0xc0) | (value & 0x3f);
                if value & 0x20 != 0 {
                    match value & 0x18 {
                        0x18 => self.set_cb2(true, ports),
                        0x10 => self.set_cb2(false, ports),
                        _ => {}
                    }
                }
                return;
            }
            let mut strobe = false;
            if self.crb & 4 != 0 {
                self.data_b = value;
                strobe = self.crb & 0x30 == 0x20;
                if strobe {
                    self.set_cb2(false, ports);
                }
            } else {
                self.ddr_b = value;
            }
            self.iob = self.data_b | !self.ddr_b;
            ports.write_port(true, self.iob);
            if strobe && self.crb & 8 != 0 {
                // Denise: "timing is not quite correct, happens next E transition".
                self.set_cb2(true, ports);
            }
            return;
        }
        if reg & 1 != 0 {
            self.cra = (self.cra & 0xc0) | (value & 0x3f);
            if value & 0x20 != 0 {
                match value & 0x18 {
                    0x18 => self.set_ca2(true, ports),
                    0x10 => self.set_ca2(false, ports),
                    _ => {}
                }
            }
            return;
        }
        if self.cra & 4 != 0 {
            self.data_a = value;
        } else {
            self.ddr_a = value;
        }
        self.ioa = self.data_a | !self.ddr_a;
        ports.write_port(false, self.ioa);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records C2 transitions; port pins pulled by `ext`.
    struct Probe {
        ext: u8,
        ca2: Vec<bool>,
        cb2: Vec<bool>,
    }

    impl PiaPorts for Probe {
        fn read_port(&mut self, pia: &Pia, b: bool) -> u8 {
            self.ext & if b { pia.iob } else { pia.ioa }
        }
        fn ca2_out(&mut self, high: bool) {
            self.ca2.push(high);
        }
        fn cb2_out(&mut self, high: bool) {
            self.cb2.push(high);
        }
    }

    #[test]
    fn ddr_and_data_share_a_register_by_cr_bit_2() {
        let mut p = Pia::default();
        let mut o = Probe { ext: 0xff, ca2: vec![], cb2: vec![] };
        p.write(2, 0x0f, &mut o); // DDRB (CRB bit 2 clear)
        assert_eq!(p.read(2, &mut o), 0x0f);
        p.write(3, 0x04, &mut o); // data
        p.write(2, 0x05, &mut o);
        assert_eq!(p.iob, 0xf5);
        o.ext = 0x3c;
        assert_eq!(p.read(2, &mut o), (0x3c & 0xf5 & 0xf0) | 0x05);
    }

    #[test]
    fn the_write_strobe_pulses_cb2_and_cb1_sets_the_flag() {
        let mut p = Pia::default();
        let mut o = Probe { ext: 0xff, ca2: vec![], cb2: vec![] };
        // CB2 pulse output (bits 5-3 = 101), data register.
        p.write(3, 0x2c, &mut o);
        p.write(2, 0x55, &mut o);
        assert_eq!(o.cb2, vec![false, true], "a write pulses CB2 low");
        // CB1 falling (bit 1 clear) sets the flag; a port-B read clears it.
        p.cb1_in(true, &mut o);
        assert_eq!(p.crb & 0x80, 0, "the inactive edge does nothing");
        p.cb1_in(false, &mut o);
        assert_eq!(p.crb & 0x80, 0x80);
        p.read(2, &mut o);
        assert_eq!(p.crb & 0x80, 0);
    }

    #[test]
    fn the_read_strobe_holds_ca2_low_until_ca1() {
        let mut p = Pia::default();
        let mut o = Probe { ext: 0xff, ca2: vec![], cb2: vec![] };
        // CA2 handshake (bits 5-3 = 100), data register.
        p.write(1, 0x24, &mut o);
        p.read(0, &mut o);
        assert_eq!(o.ca2, vec![false]);
        p.ca1_in(false, &mut o);
        assert_eq!(o.ca2, vec![false, true]);
        assert_eq!(p.cra & 0x80, 0x80);
    }
}
