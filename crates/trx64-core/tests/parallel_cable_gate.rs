//! The user-port parallel cable (parallel.rs, VICE `c64parallel.c`): a byte exchange
//! that uses every leg of the standard cable.
//!
//! The C64 writes a byte to port B ($DD01, PC2 pulses → the drive's VIA1 CB1). The
//! drive waits for CB1, reads the byte on port A through the no-handshake mirror
//! ($180F), inverts it and drives it back through the handshaking register ($1801 in
//! CA2 pulse mode → the C64's FLAG). The C64 waits for FLAG in $DD0D, reads the reply
//! on port B (PC2 pulses again → the drive lets go of the lines) and moves on.
//!
//! Needs the stock ROMs: `TRX64_ROM_DIR` (or the repo's default ROM directory) with
//! the KERNAL, BASIC, CHARGEN and a 1541 DOS; without them the tests print `[skip]`.

use std::path::{Path, PathBuf};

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
        eprintln!("[skip] parallel_cable_gate: no ROMs at {} (set TRX64_ROM_DIR)", d.display());
        None
    }
}

fn run(m: &mut Machine, cycles: u64) {
    m.run_for_full(cycles, &mut NullSink, |_, _, _, _, _, _, _| {});
}

const N: u8 = 16;
const SRC: u16 = 0xC100;
const DST: u16 = 0xC200;
const DONE: u16 = 0xC0FF;
const DRIVE_CODE: u16 = 0x0300;

/// The drive's half, at $0300, IRQs masked.
fn drive_program() -> Vec<u8> {
    vec![
        0xA9, 0x0A, 0x8D, 0x0C, 0x18, // LDA #$0A  STA $180C  PCR: CA2 pulse out, CB1 falling edge
        0xA9, 0x00, 0x8D, 0x03, 0x18, // LDA #$00  STA $1803  DDRA: port A in
        // 030A wait for the C64's byte (PC2 → CB1)
        0xAD, 0x0D, 0x18, // LDA $180D
        0x29, 0x10, //       AND #$10
        0xF0, 0xF9, //       BEQ $030A
        0x8D, 0x0D, 0x18, // STA $180D  clear CB1
        0xAD, 0x0F, 0x18, // LDA $180F  the byte, no handshake
        0x49, 0xFF, //       EOR #$FF
        0xA2, 0xFF, 0x8E, 0x03, 0x18, // LDX #$FF  STX $1803  DDRA: port A out
        0x8D, 0x01, 0x18, // STA $1801  drive the reply, handshake → FLAG
        // 0321 wait for the C64's read (PC2 → CB1)
        0xAD, 0x0D, 0x18, // LDA $180D
        0x29, 0x10, //       AND #$10
        0xF0, 0xF9, //       BEQ $0322
        0x8D, 0x0D, 0x18, // STA $180D  clear CB1
        0xA9, 0x00, 0x8D, 0x03, 0x18, // LDA #$00  STA $1803  let go
        0x4C, 0x0A, 0x03, // JMP $030A
    ]
}

/// The C64's half, at $C000.
fn c64_program() -> Vec<u8> {
    vec![
        0x78, //             SEI
        0xA2, 0x00, //       LDX #0
        // C003
        0xA9, 0xFF, 0x8D, 0x03, 0xDD, // LDA #$FF  STA $DD03  DDRB out
        0xAD, 0x0D, 0xDD, // LDA $DD0D  clear the ICR
        0xBD, 0x00, 0xC1, // LDA $C100,X
        0x8D, 0x01, 0xDD, // STA $DD01  send, PC2 pulses
        // C011 wait for FLAG
        0xAD, 0x0D, 0xDD, // LDA $DD0D
        0x29, 0x10, //       AND #$10
        0xF0, 0xF9, //       BEQ $C011
        0xA9, 0x00, 0x8D, 0x03, 0xDD, // LDA #$00  STA $DD03  DDRB in
        0xAD, 0x01, 0xDD, // LDA $DD01  the reply, PC2 pulses
        0x9D, 0x00, 0xC2, // STA $C200,X
        0xE8, //             INX
        0xE0, N, //          CPX #N
        0xD0, 0xDB, //       BNE $C003
        0xEE, 0xFF, 0xC0, // INC $C0FF
        0x4C, 0x2B, 0xC0, // JMP $C02B
    ]
}

fn source(i: u8) -> u8 {
    i.wrapping_mul(37) ^ 0x5A
}

/// Boot, install both halves, run. Returns the machine after `budget` cycles.
fn exchange(dir: &Path, cable: ParallelCableKind, budget: u64) -> Machine {
    let mut m = Machine::new();
    m.boot_from_dir(dir).expect("boot ROMs");
    run(&mut m, 2_500_000);
    m.drive8.set_parallel_cable(cable);
    for (i, b) in drive_program().iter().enumerate() {
        m.drive8.drive_ram_write(DRIVE_CODE + i as u16, *b);
    }
    m.drive8.core.reg_pc = DRIVE_CODE;
    m.drive8.core.reg_p |= 0x04;
    let src: Vec<u8> = (0..N).map(source).collect();
    m.poke(SRC, &src);
    m.poke(DST, &[0u8; N as usize]);
    m.poke(DONE, &[0]);
    m.poke(0xC000, &c64_program());
    m.c64_core.reg_pc = 0xC000;
    run(&mut m, budget);
    m
}

#[test]
fn bytes_cross_the_cable_both_ways_with_both_handshakes() {
    let Some(dir) = rom_dir() else { return };
    let m = exchange(&dir, ParallelCableKind::Standard, 200_000);
    assert_eq!(m.read_full(DONE), 1, "the C64 finished the exchange");
    for i in 0..N {
        assert_eq!(m.read_full(DST + i as u16), !source(i), "byte {i} came back inverted");
    }
}

#[test]
fn without_the_cable_the_drive_never_hears_the_c64() {
    let Some(dir) = rom_dir() else { return };
    let m = exchange(&dir, ParallelCableKind::None, 200_000);
    assert_eq!(m.read_full(DONE), 0, "no cable: no CB1, no FLAG, the C64 waits for ever");
    assert_eq!(m.read_full(DST), 0);
}

#[test]
fn the_cable_survives_a_checkpoint_round_trip() {
    let Some(dir) = rom_dir() else { return };
    let mut m = exchange(&dir, ParallelCableKind::Standard, 1_000);
    let part = m.drive8.part();
    assert!(part.parallel_cable, "the drive part records the cable");
    let json = serde_json::to_string(&part).unwrap();
    assert!(json.contains("parallelCable"), "{json}");
    let back: trx64_core::drive::DrivePart = serde_json::from_str(&json).unwrap();
    assert_eq!(back, part);
    // A checkpoint from before the cable restores without it.
    let old: trx64_core::drive::DrivePart = serde_json::from_str(&json.replace(",\"parallelCable\":true", "")).unwrap();
    assert!(!old.parallel_cable);
    run(&mut m, 200_000);
    assert_eq!(m.read_full(DONE), 1);
}
