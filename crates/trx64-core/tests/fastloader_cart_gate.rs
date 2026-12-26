//! The fast-loader cartridge in the expansion port (fastloader.rs): its VIA at $DF00
//! carries the parallel cable — data on port B, CB2's fall strobes the drive's VIA1 CB1,
//! the drive's `$1801` handshake falls on the cartridge's CB1 — its ROM stands in for
//! the KERNAL while it is in, and its VIA rides a checkpoint.
//!
//! Needs the stock ROMs (`TRX64_ROM_DIR`); the stock KERNAL doubles as the cartridge's ROM
//! so the C64 runs normally. Without them the tests print `[skip]`.

use std::path::PathBuf;

use trx64_core::c64re_snapshot::{capture_runtime_checkpoint, restore_runtime_checkpoint};
use trx64_core::fastloader::FastloaderKind;
use trx64_core::parallel::ParallelCableKind;
use trx64_core::{Machine, NullSink};

const DEFAULT_ROM_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../C64ReverseEngineeringMCP/resources/roms");

fn rom_dir() -> Option<PathBuf> {
    let d = std::env::var_os("TRX64_ROM_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(DEFAULT_ROM_DIR));
    let ok = ["kernal-901227-03.bin", "basic-901226-01.bin", "chargen-901225-01.bin"].iter().all(|f| d.join(f).exists())
        && (d.join("dos1541-325302-01+901229-05.bin").exists() || d.join("1541.bin").exists());
    if ok {
        Some(d)
    } else {
        eprintln!("[skip] fastloader_cart_gate: no ROMs at {} (set TRX64_ROM_DIR)", d.display());
        None
    }
}

fn run(m: &mut Machine, cycles: u64) {
    m.run_for_full(cycles, &mut NullSink, |_, _, _, _, _, _, _| {});
}

const DONE: u16 = 0xC0FF;

/// Boot with the cartridge in (its ROM = the stock KERNAL) and the cable in drive 8.
fn booted() -> Option<(Machine, Vec<u8>)> {
    let dir = rom_dir()?;
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    let kernal = m.kernal_rom.to_vec();
    m.attach_fastloader(FastloaderKind::ProfDos, &kernal, "stock").expect("the cartridge");
    m.cold_reset();
    m.drive8.set_parallel_cable(ParallelCableKind::Standard);
    run(&mut m, 2_500_000);
    Some((m, kernal))
}

#[test]
fn both_strobes_and_the_data_cross_the_cartridge_via() {
    let Some((mut m, _)) = booted() else { return };
    // The drive: CA2 pulse mode, port A out = $3C, then a $1801 store (the handshake).
    let drive = [
        0xA9, 0x0A, 0x8D, 0x0C, 0x18, // LDA #$0A STA $180C  PCR: CA2 pulse, CB1 falling
        0xA9, 0xFF, 0x8D, 0x03, 0x18, // LDA #$FF STA $1803  DDRA out
        0xA9, 0x3C, 0x8D, 0x01, 0x18, // LDA #$3C STA $1801  data + handshake → cart CB1
        0x4C, 0x0F, 0x03, //             JMP $030F
    ];
    for (i, b) in drive.iter().enumerate() {
        m.drive8.drive_ram_write(0x0300 + i as u16, *b);
    }
    m.drive8.core.reg_pc = 0x0300;
    m.drive8.core.reg_p |= 0x04;
    // The C64: wait for the drive's strobe on CB1 (IFR bit 4), read port B, then send $A5
    // with a CB2 pulse.
    let c64 = [
        0x78, //                         SEI
        0xA9, 0x00, 0x8D, 0x02, 0xDF, // LDA #$00 STA $DF02  DDRB in
        0xA9, 0xA0, 0x8D, 0x0C, 0xDF, // LDA #$A0 STA $DF0C  PCR: CB2 pulse out, CB1 falling
        // C00B
        0xAD, 0x0D, 0xDF, //             LDA $DF0D
        0x29, 0x10, //                   AND #$10
        0xF0, 0xF9, //                   BEQ $C00B
        0xAD, 0x00, 0xDF, //             LDA $DF00   (clears CB1)
        0x8D, 0xFE, 0xC0, //             STA $C0FE
        0xA9, 0xFF, 0x8D, 0x02, 0xDF, // LDA #$FF STA $DF02  DDRB out
        0xA9, 0xA5, 0x8D, 0x00, 0xDF, // LDA #$A5 STA $DF00  data + CB2 pulse → drive CB1
        0xEE, 0xFF, 0xC0, //             INC $C0FF
        0x4C, 0x28, 0xC0, //             JMP $C028
    ];
    m.poke(DONE, &[0]);
    m.poke(0xC000, &c64);
    m.c64_core.reg_pc = 0xC000;
    run(&mut m, 100_000);
    assert_eq!(m.read_full(DONE), 1, "the C64 saw the drive's strobe on the cartridge's CB1");
    assert_eq!(m.read_full(0xC0FE), 0x3C, "and read the drive's byte on port B");
    assert_eq!(m.fastloader.as_ref().unwrap().cable_out(), 0xA5);
    assert_ne!(m.drive8.drive_peek(0x180D) & 0x10, 0, "CB2's pulse fell on the drive's VIA1 CB1");
    assert_eq!(m.drive8.drive_peek(0x180F) & 0xA5, 0xA5 & 0x3C, "the drive sees the wired-AND");
}

/// The Turbo Trans cartridge: the same VIA with the cable on port A — the drive's strobe falls
/// on CA1, CA2's pulse falls on the drive's VIA1 CB1 — and a button on drive 8's NMI.
#[test]
fn the_turbo_trans_cable_runs_on_port_a() {
    let Some(dir) = rom_dir() else { return };
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    let kernal = m.kernal_rom.to_vec();
    m.attach_fastloader(FastloaderKind::TurboTrans, &kernal, "stock").expect("the cartridge");
    m.cold_reset();
    m.drive8.set_parallel_cable(ParallelCableKind::Standard);
    run(&mut m, 2_500_000);
    let drive = [
        0xA9, 0x0A, 0x8D, 0x0C, 0x18, // LDA #$0A STA $180C  PCR: CA2 pulse, CB1 falling
        0xA9, 0xFF, 0x8D, 0x03, 0x18, // LDA #$FF STA $1803  DDRA out
        0xA9, 0x3C, 0x8D, 0x01, 0x18, // LDA #$3C STA $1801  data + handshake → cart CA1
        0x4C, 0x0F, 0x03, //             JMP $030F
    ];
    for (i, b) in drive.iter().enumerate() {
        m.drive8.drive_ram_write(0x0300 + i as u16, *b);
    }
    m.drive8.core.reg_pc = 0x0300;
    m.drive8.core.reg_p |= 0x04;
    let c64 = [
        0x78, //                         SEI
        0xA9, 0x00, 0x8D, 0x03, 0xDF, // LDA #$00 STA $DF03  DDRA in
        0xA9, 0x0A, 0x8D, 0x0C, 0xDF, // LDA #$0A STA $DF0C  PCR: CA2 pulse out, CA1 falling
        // C00B
        0xAD, 0x0D, 0xDF, //             LDA $DF0D
        0x29, 0x02, //                   AND #$02
        0xF0, 0xF9, //                   BEQ $C00B
        0xAD, 0x01, 0xDF, //             LDA $DF01   (clears CA1, pulses CA2)
        0x8D, 0xFE, 0xC0, //             STA $C0FE
        0xA9, 0xFF, 0x8D, 0x03, 0xDF, // LDA #$FF STA $DF03  DDRA out
        0xA9, 0xA5, 0x8D, 0x01, 0xDF, // LDA #$A5 STA $DF01  data + CA2 pulse → drive CB1
        0xEE, 0xFF, 0xC0, //             INC $C0FF
        0x4C, 0x28, 0xC0, //             JMP $C028
    ];
    m.poke(DONE, &[0]);
    m.poke(0xC000, &c64);
    m.c64_core.reg_pc = 0xC000;
    run(&mut m, 100_000);
    assert_eq!(m.read_full(DONE), 1, "the C64 saw the drive's strobe on the cartridge's CA1");
    assert_eq!(m.read_full(0xC0FE), 0x3C, "and read the drive's byte on port A");
    assert_eq!(m.fastloader.as_ref().unwrap().cable_out(), 0xA5);
    assert_ne!(m.drive8.drive_peek(0x180D) & 0x10, 0, "CA2's pulse fell on the drive's VIA1 CB1");
    assert_eq!(m.drive8.drive_peek(0x180F) & 0xA5, 0xA5 & 0x3C, "the drive sees the wired-AND");

    // The button: the drive leaves its loop through the NMI (the I flag does not mask it).
    let sp = m.drive8.core.reg_sp;
    assert!((0x030F..=0x0311).contains(&m.drive8.core.reg_pc), "the drive sits in its loop");
    m.fastloader_button().expect("a Turbo Trans has a button");
    run(&mut m, 20);
    let pc = m.drive8.core.reg_pc;
    assert!(!(0x030F..=0x0311).contains(&pc) || m.drive8.core.reg_sp != sp, "the drive took the NMI (pc ${pc:04X})");
}

/// The Prologic cartridge: a PIA at $DE5C/$DE5D with the cable on port A. The drive's
/// strobe sets CA1's flag; a port-A read in pulse mode strobes the drive's VIA1 CB1.
#[test]
fn the_prologic_cartridge_pia_sits_at_de5c() {
    let Some(dir) = rom_dir() else { return };
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    let kernal = m.kernal_rom.to_vec();
    m.attach_fastloader(FastloaderKind::Prologic, &kernal, "stock").expect("the cartridge");
    m.cold_reset();
    m.drive8.set_parallel_cable(ParallelCableKind::Standard);
    run(&mut m, 2_500_000);
    let drive = [
        0xA9, 0x0A, 0x8D, 0x0C, 0x18, // LDA #$0A STA $180C  PCR: CA2 pulse, CB1 falling
        0xA9, 0xFF, 0x8D, 0x03, 0x18, // LDA #$FF STA $1803  DDRA out
        0xA9, 0x3C, 0x8D, 0x01, 0x18, // LDA #$3C STA $1801  data + handshake → cart CA1
        0x4C, 0x0F, 0x03, //             JMP $030F
    ];
    for (i, b) in drive.iter().enumerate() {
        m.drive8.drive_ram_write(0x0300 + i as u16, *b);
    }
    m.drive8.core.reg_pc = 0x0300;
    m.drive8.core.reg_p |= 0x04;
    let c64 = [
        0x78, //                         SEI
        0xA9, 0x00, 0x8D, 0x5C, 0xDE, // LDA #$00 STA $DE5C  DDRA in (CRA bit 2 clear)
        0xA9, 0x2C, 0x8D, 0x5D, 0xDE, // LDA #$2C STA $DE5D  CRA: CA2 pulse, data, CA1 falling
        // C00B
        0xAD, 0x5D, 0xDE, //             LDA $DE5D
        0x29, 0x80, //                   AND #$80     (CA1 flag)
        0xF0, 0xF9, //                   BEQ $C00B
        0xAD, 0x5C, 0xDE, //             LDA $DE5C    (clears it, pulses CA2)
        0x8D, 0xFE, 0xC0, //             STA $C0FE
        0xEE, 0xFF, 0xC0, //             INC $C0FF
        0x4C, 0x1A, 0xC0, //             JMP *
    ];
    m.poke(DONE, &[0]);
    m.poke(0xC000, &c64);
    m.c64_core.reg_pc = 0xC000;
    run(&mut m, 100_000);
    assert_eq!(m.read_full(DONE), 1, "the C64 saw the drive's strobe on the PIA's CA1");
    assert_eq!(m.read_full(0xC0FE), 0x3C, "and read the drive's byte on port A");
    assert_ne!(m.drive8.drive_peek(0x180D) & 0x10, 0, "the CA2 pulse fell on the drive's VIA1 CB1");
    let f = m.fastloader.as_ref().unwrap();
    assert!(f.decodes(0xDE5C) && f.decodes(0xDE5D) && !f.decodes(0xDE5E) && !f.decodes(0xDF00));
}

#[test]
fn only_the_turbo_trans_has_a_button() {
    let mut m = Machine::new();
    assert!(m.fastloader_button().is_err(), "no cartridge");
    m.attach_fastloader(FastloaderKind::ProfDos, &[0; 0x2000], "x").unwrap();
    assert!(m.fastloader_button().is_err(), "the ProfDOS cartridge has none");
    assert_eq!(FastloaderKind::parse("Turbo Trans"), Some(FastloaderKind::TurboTrans));
}

#[test]
fn pulling_the_cartridge_gives_the_kernal_back() {
    let Some((mut m, kernal)) = booted() else { return };
    m.kernal_rom.copy_from_slice(&[0xEA; 0x2000]); // something else in the cartridge's place
    m.detach_fastloader();
    assert!(m.fastloader.is_none());
    // The machine's KERNAL is the one the cartridge stood in for (the boot one), not
    // whatever the cartridge left in `kernal_rom`.
    assert_eq!(&m.kernal_rom[..], &kernal[..]);
}

#[test]
fn the_cartridge_via_rides_a_checkpoint() {
    let Some((mut m, kernal)) = booted() else { return };
    let c64 = [
        0xA9, 0xFF, 0x8D, 0x02, 0xDF, // DDRB out
        0xA9, 0x5A, 0x8D, 0x00, 0xDF, // PRB = $5A
        0xA9, 0xE0, 0x8D, 0x0C, 0xDF, // PCR = $E0
        0x4C, 0x0F, 0xC0,
    ];
    m.poke(0xC000, &c64);
    m.c64_core.reg_pc = 0xC000;
    run(&mut m, 1_000);
    let cp = capture_runtime_checkpoint(&m, "", "", None, None, None, None);
    assert_eq!(cp["fastloader"]["kind"], "profdos");

    let dir = rom_dir().unwrap();
    let mut m2 = Machine::new();
    m2.boot_from_dir(&dir).expect("boot ROMs");
    m2.attach_fastloader(FastloaderKind::ProfDos, &kernal, "stock").unwrap();
    m2.cold_reset();
    restore_runtime_checkpoint(&mut m2, &cp).expect("restore");
    let f = m2.fastloader.as_ref().unwrap();
    assert_eq!(f.cable_out(), 0x5A);
    assert_eq!(f.peek(0xDF0C), 0xE0);

    // No node: the cartridge's VIA comes back from reset.
    let mut old = cp.clone();
    old.as_object_mut().unwrap().remove("fastloader");
    restore_runtime_checkpoint(&mut m2, &old).expect("restore old");
    assert_eq!(m2.fastloader.as_ref().unwrap().cable_out(), 0xff);
}

#[test]
fn a_rom_of_the_wrong_size_is_refused() {
    let mut m = Machine::new();
    assert!(m.attach_fastloader(FastloaderKind::ProfDos, &[0; 100], "x").is_err());
    assert!(m.attach_fastloader(FastloaderKind::ProfDos, &[0; 0x2002], "prg").is_ok(), "a PRG load address is dropped");
}
