//! A speeder board's 2 MHz clock (drive_speeder.rs): in the same C64 time a drive at
//! 2 MHz runs twice the cycles of one at 1 MHz, and the board rides a checkpoint.
//!
//! Needs the stock ROMs (`TRX64_ROM_DIR`); without them the tests print `[skip]`. No
//! board ROM is needed: the probe runs from drive RAM.

use std::path::PathBuf;

use trx64_core::c64re_snapshot::{capture_runtime_checkpoint, restore_runtime_checkpoint};
use trx64_core::drive_speeder::SpeederKind;
use trx64_core::{Machine, NullSink};

const DEFAULT_ROM_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../C64ReverseEngineeringMCP/resources/roms");

fn rom_dir() -> Option<PathBuf> {
    let d = std::env::var_os("TRX64_ROM_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(DEFAULT_ROM_DIR));
    let ok = ["kernal-901227-03.bin", "basic-901226-01.bin", "chargen-901225-01.bin"].iter().all(|f| d.join(f).exists())
        && (d.join("dos1541-325302-01+901229-05.bin").exists() || d.join("1541.bin").exists());
    if ok {
        Some(d)
    } else {
        eprintln!("[skip] drive_speeder_gate: no ROMs at {} (set TRX64_ROM_DIR)", d.display());
        None
    }
}

fn run(m: &mut Machine, cycles: u64) {
    m.run_for_full(cycles, &mut NullSink, |_, _, _, _, _, _, _| {});
}

/// At $0300: a write to the clock control (`ctl`), then count in $0010/$0011 for ever.
fn counter(ctl: u16) -> Vec<u8> {
    vec![
        0x8D, ctl as u8, (ctl >> 8) as u8, // STA ctl
        0xA9, 0x00, 0x85, 0x10, 0x85, 0x11, // LDA #0  STA $10  STA $11
        // 0309
        0xE6, 0x10, //       INC $10
        0xD0, 0xFC, //       BNE $0309
        0xE6, 0x11, //       INC $11
        0x4C, 0x09, 0x03, // JMP $0309
    ]
}

/// Boot, fit the board, run the counter with control write `ctl` for `cycles` of C64 time.
fn count(ctl: u16, cycles: u64) -> Option<(Machine, u32)> {
    let dir = rom_dir()?;
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    run(&mut m, 2_500_000);
    m.drive8.set_speeder(SpeederKind::ProfDosR3R4).expect("a 1541 takes the board");
    for (i, b) in counter(ctl).iter().enumerate() {
        m.drive8.drive_ram_write(0x0300 + i as u16, *b);
    }
    m.drive8.core.reg_pc = 0x0300;
    m.drive8.core.reg_p |= 0x04;
    run(&mut m, cycles);
    let n = m.drive8.drive_ram_read(0x10) as u32 | (m.drive8.drive_ram_read(0x11) as u32) << 8;
    Some((m, n))
}

#[test]
fn two_megahertz_runs_twice_the_cycles_in_the_same_time() {
    let Some((m_slow, slow)) = count(0x6802, 200_000) else { return }; // A1: 1 MHz
    let Some((m_fast, fast)) = count(0x6804, 200_000) else { return }; // A2: 2 MHz
    assert!(!m_slow.drive8.speeder_fast() && m_fast.drive8.speeder_fast());
    let ratio = fast as f64 / slow as f64;
    eprintln!("counter: {slow} at 1 MHz, {fast} at 2 MHz, ratio {ratio:.3}");
    assert!((1.98..2.02).contains(&ratio), "twice the work in the same C64 time (ratio {ratio:.3})");
}

#[test]
fn automatic_mode_runs_ram_code_at_two_megahertz() {
    // $6800: automatic. The loop is in RAM (A14 clear), so it runs at 2 MHz.
    let Some((_, slow)) = count(0x6802, 200_000) else { return };
    let Some((m, auto)) = count(0x6800, 200_000) else { return };
    assert!(m.drive8.speeder_fast());
    let ratio = auto as f64 / slow as f64;
    assert!((1.98..2.02).contains(&ratio), "RAM code at 2 MHz (ratio {ratio:.3})");
}

#[test]
fn the_board_rides_a_checkpoint() {
    let Some((m, _)) = count(0x6804, 50_000) else { return };
    // The drive core blob as the daemon passes it (on a copy: the capture syncs clocks).
    let blob = trx64_core::drive_snapshot::capture_drive1541(&mut m.drive8.clone());
    let cp = capture_runtime_checkpoint(&m, "", "", Some(&blob), None, None, None);
    let part = serde_json::to_string(&cp["drivePart"]).unwrap();
    assert!(part.contains("\"speeder\"") && part.contains("profdos-r3r4"), "{part}");

    let dir = rom_dir().unwrap();
    let mut m2 = Machine::new();
    m2.boot_from_dir(&dir).expect("boot ROMs");
    restore_runtime_checkpoint(&mut m2, &cp).expect("restore");
    assert_eq!(m2.drive8.speeder(), SpeederKind::ProfDosR3R4);
    assert!(m2.drive8.speeder_fast(), "the clock comes back at 2 MHz");
    let mut a = m;
    let mut b = m2;
    run(&mut a, 100_000);
    run(&mut b, 100_000);
    assert_eq!(
        (a.drive8.drive_ram_read(0x10), a.drive8.drive_ram_read(0x11)),
        (b.drive8.drive_ram_read(0x10), b.drive8.drive_ram_read(0x11)),
        "the restored drive runs on identically"
    );

    // A checkpoint without the board takes it out.
    let mut old = cp.clone();
    old["drivePart"].as_object_mut().unwrap().remove("speeder");
    restore_runtime_checkpoint(&mut b, &old).expect("restore old");
    assert_eq!(b.drive8.speeder(), SpeederKind::None);
}

#[test]
fn only_a_1541_takes_a_board() {
    let mut m = Machine::new();
    assert!(m.drive8.set_speeder(SpeederKind::ProfDosR3R4).is_ok());
    assert!(m.drive8.set_speeder(SpeederKind::None).is_ok());
    assert!(m.drive8.set_speeder_rom(Some(vec![0; 100])).is_err() || m.drive8.speeder() == SpeederKind::None);
}

/// The SpeedDOS Expert board: its Add-on ROM at $8000 (`$FF` past its end, to $BFFF) over
/// the drive ROM's DOS, under a fitted RAM bank, seen alike by the monitor and the CPU.
#[test]
fn the_expert_addon_sits_at_8000_over_the_dos() {
    let mut m = Machine::new();
    m.drive8.set_speeder(SpeederKind::SpeedDosExpert).expect("a 1541 takes the board");
    let stock_c000 = m.drive8.drive_peek(0xc000);
    let stock_8000 = m.drive8.drive_peek(0x8000);
    // Without its ROM the drive ROM shows through.
    assert_eq!(m.drive8.drive_peek(0x8000), stock_8000);
    assert!(m.drive8.set_speeder_rom(Some(vec![0; 0x1800])).is_err(), "6 KiB is no Add-on size");
    let addon: Vec<u8> = (0..0x1000).map(|i| (i * 7 + 3) as u8).collect();
    m.drive8.set_speeder_rom(Some(addon.clone())).expect("a 4 KiB Add-on");
    assert_eq!(m.drive8.drive_peek(0x8000), addon[0]);
    assert_eq!(m.drive8.drive_peek(0x8fff), addon[0xfff]);
    assert_eq!(m.drive8.drive_peek(0x9000), 0xff);
    assert_eq!(m.drive8.drive_peek(0xbfff), 0xff);
    assert_eq!(m.drive8.drive_peek(0xc000), stock_c000, "the DOS stays");
    // A 32 KiB Expert drive ROM gives its $8000-$BFFF.
    let whole: Vec<u8> = (0..0x8000).map(|i| (i >> 8) as u8).collect();
    m.drive8.set_speeder_rom(Some(whole)).expect("a 32 KiB image");
    assert_eq!(m.drive8.drive_peek(0xa100), 0x21);
    assert_eq!(m.drive8.drive_peek(0xc000), stock_c000);
    // A RAM bank at $A000 covers the ROM there, not at $8000.
    m.drive8.set_ram_expansion(0x10).expect("the $A000 bank");
    assert_eq!(m.drive8.drive_peek(0xa100), 0x00);
    assert_eq!(m.drive8.drive_peek(0x8100), 0x01);

    // The CPU: LDA $8123 / STA $10 / LDA $9000 / STA $11 / JMP *.
    let Some(dir) = rom_dir() else { return };
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    run(&mut m, 2_500_000);
    m.drive8.set_speeder(SpeederKind::SpeedDosExpert).expect("board");
    m.drive8.set_speeder_rom(Some(addon.clone())).expect("Add-on");
    let prog = [0xAD, 0x23, 0x81, 0x85, 0x10, 0xAD, 0x00, 0x90, 0x85, 0x11, 0x4C, 0x0A, 0x03];
    for (i, b) in prog.iter().enumerate() {
        m.drive8.drive_ram_write(0x0300 + i as u16, *b);
    }
    m.drive8.core.reg_pc = 0x0300;
    m.drive8.core.reg_p |= 0x04;
    run(&mut m, 10_000);
    assert_eq!(m.drive8.drive_ram_read(0x10), addon[0x123]);
    assert_eq!(m.drive8.drive_ram_read(0x11), 0xff);
}

/// The SuperCard+: its ROM's 2 KiB window at $1000-$17FF (the open-bus gap) in a 1541 and,
/// moved with the board, in a 1571; no other board fits a 1571. The CPU reads it too.
#[test]
fn the_turbotrans_board_pages_its_ram_and_rides_a_checkpoint() {
    // ROM slices told apart: byte = slice number.
    let rom: Vec<u8> = (0..0x8000).map(|i| (i >> 13) as u8 + 0x10).collect();
    let Some(dir) = rom_dir() else { return };
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    run(&mut m, 2_500_000);
    let stock_c000 = m.drive8.drive_peek(0xc000);
    let stock_a000 = m.drive8.drive_peek(0xa000);
    m.drive8.set_ram_expansion(0x10).expect("$A000 bank");
    m.drive8.set_speeder(SpeederKind::TurboTrans).expect("a 1541 takes it");
    assert!(m.drive8.set_speeder_rom(Some(vec![0; 0x4000])).is_err(), "the ROM is 32 KiB");
    m.drive8.set_speeder_rom(Some(rom.clone())).expect("ROM");
    m.drive8.power_on_reset();
    run(&mut m, 10);
    // Power-on: the board ROM, slices C000/A000/8000/E000 in that order; $A000 is the bank.
    assert_eq!(m.drive8.drive_peek(0xc000), 0x10);
    assert_eq!(m.drive8.drive_peek(0x8000), 0x12);
    assert_eq!(m.drive8.drive_peek(0xe000), 0x13);
    assert_eq!(m.drive8.drive_peek(0xa000), 0x00, "the $A000 bank covers the ROM slice");

    // The drive CPU: RAM window on, page 2, a byte in each half, a byte at $A000, ROM off.
    let prog = [
        0x8D, 0x00, 0x28, //             STA $2800  RAM window on
        0x8D, 0x00, 0x48, //             STA $4800  page 0
        0x8D, 0x00, 0x50, //             STA $5000  page 1
        0x8D, 0x00, 0x50, //             STA $5000  page 2
        0xA9, 0x5A, 0x8D, 0x23, 0x68, // LDA #$5A STA $6823
        0xA9, 0xA5, 0x8D, 0x23, 0x70, // LDA #$A5 STA $7023
        0xA9, 0x77, 0x8D, 0x00, 0xA0, // LDA #$77 STA $A000  (board ROM on: the bank takes it)
        0x8D, 0x00, 0x08, //             STA $0800  board ROM off
        0xA9, 0x66, 0x8D, 0x01, 0xA0, // LDA #$66 STA $A001  (board ROM off: dropped)
        0x4C, 0x23, 0x03, //             JMP *
    ];
    for (i, b) in prog.iter().enumerate() {
        m.drive8.drive_ram_write(0x0300 + i as u16, *b);
    }
    m.drive8.core.reg_pc = 0x0300;
    m.drive8.core.reg_p |= 0x04;
    run(&mut m, 2_000);
    assert_eq!(m.drive8.core.reg_pc, 0x0323, "the program ran");
    assert_eq!(m.drive8.drive_peek(0x6823), 0x5a);
    assert_eq!(m.drive8.drive_peek(0x6c23), 0x5a, "1 KiB mirrored through $6800-$6FFF");
    assert_eq!(m.drive8.drive_peek(0x7023), 0xa5, "the second 256 KiB");
    assert_eq!(m.drive8.drive_peek(0xc000), stock_c000, "board ROM off: the drive ROM's DOS");
    assert_eq!(m.drive8.drive_peek(0xa000), stock_a000, "and $A000 over the bank");
    let bytes = m.drive8.turbotrans_bytes().expect("the board's RAM");
    assert_eq!(bytes.len(), 2 * 0x402, "two non-zero pages");

    // A checkpoint: the switches, the page and the RAM come back.
    let blob = trx64_core::drive_snapshot::capture_drive1541(&mut m.drive8.clone());
    let cp = capture_runtime_checkpoint(&m, "", "", Some(&blob), None, None, None);
    assert!(cp.get("driveTurboTrans").is_some());
    let mut m2 = Machine::new();
    m2.boot_from_dir(&dir).expect("boot ROMs");
    m2.drive8.set_speeder(SpeederKind::TurboTrans).unwrap();
    m2.drive8.set_speeder_rom(Some(rom.clone())).unwrap();
    restore_runtime_checkpoint(&mut m2, &cp).expect("restore");
    assert_eq!(m2.drive8.drive_peek(0x6823), 0x5a);
    assert_eq!(m2.drive8.drive_peek(0x7023), 0xa5);
    assert_eq!(m2.drive8.drive_peek(0xc000), stock_c000);
    assert_eq!(m2.drive8.turbotrans_bytes(), Some(bytes));

    // A power cycle clears the RAM disk and turns the board ROM back on.
    m2.set_drive_power(trx64_core::drive::DrivePosition::A, false).unwrap();
    m2.set_drive_power(trx64_core::drive::DrivePosition::A, true).unwrap();
    assert_eq!(m2.drive8.turbotrans_bytes(), Some(vec![]));
    assert_eq!(m2.drive8.drive_peek(0xc000), 0x10);
}

/// Load `prog` at $0300 in drive 8 and run it (I set) until it sits at `stop`.
fn drive_run(m: &mut Machine, prog: &[u8], stop: u16) {
    for (i, b) in prog.iter().enumerate() {
        m.drive8.drive_ram_write(0x0300 + i as u16, *b);
    }
    m.drive8.core.reg_pc = 0x0300;
    m.drive8.core.reg_p |= 0x04;
    run(m, 2_000);
    assert_eq!(m.drive8.core.reg_pc, stop, "the drive program ran");
}

#[test]
fn the_prologic_boards_map_their_rom_and_switch_40_tracks() {
    // A ROM whose bytes tell the offset apart and have bits 5 and 7 differ.
    let rom: Vec<u8> = (0..0x4000usize).map(|i| ((i >> 8) as u8) ^ 0x20).collect();
    let swap = |v: u8| (v & !0xa0) | ((v & 0x20) << 2) | ((v & 0x80) >> 2);
    let Some(dir) = rom_dir() else { return };
    for kind in [SpeederKind::Prologic, SpeederKind::PrologicClassic] {
        let mut m = Machine::new();
        m.boot_from_dir(&dir).expect("boot ROMs");
        run(&mut m, 2_500_000);
        let stock_c000 = m.drive8.drive_peek(0xc000);
        m.drive8.set_speeder(kind).unwrap();
        assert!(m.drive8.set_speeder_rom(Some(vec![0; 0x8000])).is_err(), "the ROM is 16 KiB");
        m.drive8.set_speeder_rom(Some(rom.clone())).unwrap();
        let fix = |v: u8| if kind == SpeederKind::Prologic { swap(v) } else { v };
        assert_eq!(m.drive8.drive_peek(0xa123), fix(rom[0x0123]), "{kind:?} $A000");
        assert_eq!(m.drive8.drive_peek(0xb7ff), fix(rom[0x17ff]));
        assert_eq!(m.drive8.drive_peek(0xe456), fix(rom[0x2456]));
        assert_eq!(m.drive8.drive_peek(0xf900), fix(rom[0x3900]), "top page, 35 tracks");
        assert_eq!(m.drive8.drive_peek(0xc000), stock_c000, "the DOS's $C000 stays");
        // 40-track mode: the top page comes from $1800.
        let prog: &[u8] = if kind == SpeederKind::Prologic {
            &[0x8D, 0x20, 0xB0, 0x4C, 0x03, 0x03] // STA $B020 (A5 set); JMP *
        } else {
            &[0xA9, 0x00, 0x8D, 0x04, 0xB8, 0x4C, 0x05, 0x03] // LDA #0 STA $B804; JMP *
        };
        let stop = 0x0300 + prog.len() as u16 - 3;
        drive_run(&mut m, prog, stop);
        assert_eq!(m.drive8.drive_peek(0xf900), fix(rom[0x1900]), "{kind:?} 40-track top page");
        // The part round-trips through a checkpoint.
        let blob = trx64_core::drive_snapshot::capture_drive1541(&mut m.drive8.clone());
        let cp = capture_runtime_checkpoint(&m, "", "", Some(&blob), None, None, None);
        let mut m2 = Machine::new();
        m2.boot_from_dir(&dir).expect("boot ROMs");
        m2.drive8.set_speeder(kind).unwrap();
        m2.drive8.set_speeder_rom(Some(rom.clone())).unwrap();
        restore_runtime_checkpoint(&mut m2, &cp).expect("restore");
        assert_eq!(m2.drive8.drive_peek(0xf900), fix(rom[0x1900]), "40-track mode restored");
    }
}

#[test]
fn the_prologic_classic_pia_carries_the_cable_and_its_strobes() {
    let Some(dir) = rom_dir() else { return };
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    run(&mut m, 2_500_000);
    m.drive8.set_parallel_cable(trx64_core::parallel::ParallelCableKind::Standard);
    m.drive8.set_speeder(SpeederKind::PrologicClassic).unwrap();
    m.drive8.set_speeder_rom(Some(vec![0xea; 0x4000])).unwrap();
    // The drive: PIA port B out = $3C with the CB2 pulse (CRB = $2C after DDRB = $FF);
    // the clock register to 2 MHz ($B800 bit 0 clear) and read back.
    let prog = [
        0xA9, 0xFF, 0x8D, 0x08, 0xB8, // LDA #$FF STA $B808  DDRB (CRB bit 2 clear)
        0xA9, 0x2C, 0x8D, 0x0C, 0xB8, // LDA #$2C STA $B80C  CRB: CB2 pulse, data, CB1 falling
        0xA9, 0x3C, 0x8D, 0x08, 0xB8, // LDA #$3C STA $B808  data + CB2 pulse → C64 FLAG
        0xA9, 0xFE, 0x8D, 0x00, 0xB8, // LDA #$FE STA $B800  2 MHz
        0xAD, 0x00, 0xB8, 0x85, 0x10, // LDA $B800 STA $10
        0x4C, 0x19, 0x03, //             JMP *
    ];
    // The C64: wait for FLAG (the PIA's CB2 pulse), read port B (its PC2 pulse is the
    // PIA's CB1), keep the byte.
    let c64 = [
        0x78, //                         SEI
        0xA9, 0x00, 0x8D, 0x03, 0xDD, // LDA #$00 STA $DD03  DDRB in
        0xAD, 0x0D, 0xDD, //             C006: LDA $DD0D
        0x29, 0x10, //                   AND #$10
        0xF0, 0xF9, //                   BEQ $C006
        0xAD, 0x01, 0xDD, //             LDA $DD01
        0x8D, 0xFE, 0xC0, //             STA $C0FE
        0xEE, 0xFF, 0xC0, //             INC $C0FF
        0x4C, 0x16, 0xC0, //             JMP *
    ];
    m.poke(0xC0FF, &[0]);
    m.poke(0xC000, &c64);
    m.c64_core.reg_pc = 0xC000;
    drive_run(&mut m, &prog, 0x0319);
    run(&mut m, 2_000);
    assert_eq!(m.drive8.drive_ram_read(0x10), 0xfe, "the clock register reads back");
    assert_eq!(m.drive8.drive_peek(0xb800), 0xfe);
    assert_eq!(m.read_full(0xC0FF), 1, "the CB2 pulse reached the C64's FLAG");
    assert_eq!(m.read_full(0xC0FE), 0x3c, "and the PIA's port B is on the cable");
    assert_ne!(m.drive8.drive_peek(0xb80c) & 0x80, 0, "PC2 fell on the PIA's CB1");
}

#[test]
fn the_dolphindos3_pia_at_5000_carries_the_cable_on_port_a() {
    use trx64_core::drive::{Board, DrivePosition};
    let Some(dir) = rom_dir() else { return };
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    run(&mut m, 2_500_000);
    m.drive8.set_parallel_cable(trx64_core::parallel::ParallelCableKind::Standard);
    m.drive8.set_speeder(SpeederKind::DolphinDos3).expect("a 1541 takes it");
    // The drive: PIA port A out = $3C, then a port-A read in CA2 pulse mode (the strobe).
    let prog = [
        0xA9, 0xFF, 0x8D, 0x00, 0x50, // LDA #$FF STA $5000  DDRA (CRA bit 2 clear)
        0xA9, 0x2C, 0x8D, 0x01, 0x50, // LDA #$2C STA $5001  CRA: CA2 pulse, data, CA1 falling
        0xA9, 0x3C, 0x8D, 0x04, 0x50, // LDA #$3C STA $5004  data (a mirror)
        0xAD, 0x00, 0x5F, //             LDA $5F00  (pulses CA2 → C64 FLAG)
        0x4C, 0x12, 0x03, //             JMP *
    ];
    let c64 = [
        0x78, //                         SEI
        0xA9, 0x00, 0x8D, 0x03, 0xDD, // LDA #$00 STA $DD03  DDRB in
        0xAD, 0x0D, 0xDD, //             C006: LDA $DD0D
        0x29, 0x10, //                   AND #$10
        0xF0, 0xF9, //                   BEQ $C006
        0xAD, 0x01, 0xDD, //             LDA $DD01  (PC2 → the PIA's CA1)
        0x8D, 0xFE, 0xC0, //             STA $C0FE
        0xEE, 0xFF, 0xC0, //             INC $C0FF
        0x4C, 0x16, 0xC0, //             JMP *
    ];
    m.poke(0xC0FF, &[0]);
    m.poke(0xC000, &c64);
    m.c64_core.reg_pc = 0xC000;
    drive_run(&mut m, &prog, 0x0312);
    run(&mut m, 2_000);
    assert_eq!(m.read_full(0xC0FF), 1, "the CA2 pulse reached the C64's FLAG");
    assert_eq!(m.read_full(0xC0FE), 0x3c, "the PIA's port A is on the cable");
    assert_ne!(m.drive8.drive_peek(0x5001) & 0x80, 0, "PC2 fell on the PIA's CA1");
    assert_eq!(m.drive8.drive_peek(0x5000), 0x3c);

    // A 1571 takes the board too: the PIA sits over the CIA at $5000.
    let mut m = Machine::new();
    m.set_drive_power(DrivePosition::A, false).unwrap();
    m.set_drive_board(DrivePosition::A, Board::B1571).unwrap();
    m.drive8.set_speeder(SpeederKind::DolphinDos3).expect("a 1571 takes it");
    assert_eq!(m.drive8.drive_peek(0x5001), 0, "the PIA's CRA after reset");
    assert!(m.drive8.board_1571().unwrap().rotation.denise_port_a, "VIA1 port A as Denise has it");
    m.drive8.set_speeder(SpeederKind::None).unwrap();
    assert!(!m.drive8.board_1571().unwrap().rotation.denise_port_a, "and VICE's rule without the board");
    assert!(m.drive8.set_speeder(SpeederKind::PrologicClassic).is_err(), "no Prologic in a 1571");
}

#[test]
fn the_profdos_r5r6_board_and_the_cable_on_a_1571_cia() {
    use trx64_core::drive::{Board, DrivePosition};
    let Some(dir) = rom_dir() else { return };
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    assert!(m.drive8.set_speeder(SpeederKind::ProfDosR5R6).is_err(), "a 1541 takes no R5/R6 board");
    m.set_drive_power(DrivePosition::A, false).unwrap();
    m.set_drive_board(DrivePosition::A, Board::B1571).unwrap();
    if m.drive8.load_rom_1571(&dir, false).is_err() {
        return;
    }
    m.set_drive_power(DrivePosition::A, true).unwrap();
    run(&mut m, 2_500_000);

    // The board: the GCR encoder over its 8 KiB ROM at $6000-$7FFF.
    let rom: Vec<u8> = (0..0x2000).map(|i| (i * 7 + 3) as u8).collect();
    m.drive8.set_speeder(SpeederKind::ProfDosR5R6).expect("a 1571 takes it");
    m.drive8.set_speeder_rom(Some(rom.clone())).unwrap();
    assert_eq!(m.drive8.drive_peek(0x6123), rom[0x123]);
    assert_eq!(m.drive8.drive_peek(0x7005), rom[0x1005], "$7000: the nibble lines from nibble 0");

    // The cable on the CIA's port B: a port-B write pulses PC (the C64's FLAG), the C64's
    // $DD01 read pulses PC2 (the CIA's FLAG).
    m.drive8.set_parallel_cable(trx64_core::parallel::ParallelCableKind::Standard);
    let prog = [
        0x78, //                         0300: SEI
        0xA9, 0xFF, 0x8D, 0x03, 0x40, // LDA #$FF STA $4003  DDRB out
        0xA9, 0x3C, 0x8D, 0x01, 0x40, // LDA #$3C STA $4001  (PC → the C64's FLAG)
        0xAD, 0x0D, 0x40, //             030B: LDA $400D
        0x29, 0x10, //                   AND #$10
        0xF0, 0xF9, //                   BEQ $030B
        0x8D, 0x00, 0x07, //             STA $0700
        0x4C, 0x15, 0x03, //             JMP *
    ];
    let c64 = [
        0x78, //                         SEI
        0xA9, 0x00, 0x8D, 0x03, 0xDD, // LDA #$00 STA $DD03  DDRB in
        0xAD, 0x0D, 0xDD, //             C006: LDA $DD0D
        0x29, 0x10, //                   AND #$10
        0xF0, 0xF9, //                   BEQ $C006
        0xAD, 0x01, 0xDD, //             LDA $DD01  (PC2 → the CIA's FLAG)
        0x8D, 0xFE, 0xC0, //             STA $C0FE
        0xEE, 0xFF, 0xC0, //             INC $C0FF
        0x4C, 0x16, 0xC0, //             JMP *
    ];
    m.drive8.drive_ram_write(0x0700, 0);
    for (i, b) in prog.iter().enumerate() {
        m.drive8.drive_ram_write(0x0300 + i as u16, *b);
    }
    m.poke(0xC0FF, &[0]);
    m.poke(0xC000, &c64);
    m.c64_core.reg_pc = 0xC000;
    {
        let b = m.drive8.board_1571_mut().unwrap();
        b.core.reg_pc = 0x0300;
        b.core.reg_p |= 0x04;
    }
    run(&mut m, 20_000);
    assert_eq!(m.read_full(0xC0FF), 1, "the CIA's PC reached the C64's FLAG");
    assert_eq!(m.read_full(0xC0FE), 0x3c, "the CIA's port B is on the cable");
    assert_eq!(m.drive8.drive_peek(0x0700), 0x10, "PC2 reached the CIA's FLAG");
}

#[test]
fn the_prospeed_board_banks_its_rom_and_carries_the_cable_on_its_8520() {
    use trx64_core::drive::{Board, DrivePosition};
    let Some(dir) = rom_dir() else { return };
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    assert!(m.drive8.set_speeder(SpeederKind::ProSpeed1571).is_err(), "a 1541 takes no ProSpeed");
    m.set_drive_power(DrivePosition::A, false).unwrap();
    m.set_drive_board(DrivePosition::A, Board::B1571).unwrap();
    if m.drive8.load_rom_1571(&dir, false).is_err() {
        return;
    }
    m.set_drive_power(DrivePosition::A, true).unwrap();
    run(&mut m, 2_500_000);
    let stock_a123 = m.drive8.drive_peek(0xa123);
    let rom: Vec<u8> = (0..0x10000usize).map(|i| ((i >> 8) as u8) ^ (i as u8).rotate_left(3)).collect();
    m.drive8.set_speeder(SpeederKind::ProSpeed1571).expect("a 1571 takes it");
    assert!(m.drive8.set_speeder_rom(Some(vec![0; 0x8000])).is_err(), "the ROM is 64 KiB");
    m.drive8.set_speeder_rom(Some(rom.clone())).unwrap();
    // Port A floats high: the upper bank, the copy window shut, 40 tracks' top page.
    assert_eq!(m.drive8.drive_peek(0xa123), rom[0xa123]);
    assert_eq!(m.drive8.drive_peek(0xc123), rom[0xc123]);
    assert_eq!(m.drive8.drive_peek(0xfa00), rom[0xfa00]);
    assert_eq!(m.drive8.drive_peek(0x8100), 0, "the RAM at $8000");

    // The cable on the 8520's port B, then port A = $01: the lower bank, the RAM hidden.
    m.drive8.set_parallel_cable(trx64_core::parallel::ParallelCableKind::Standard);
    let prog = [
        0x78, //                         0300: SEI
        0xA9, 0xFF, 0x8D, 0x23, 0x9E, // LDA #$FF STA $9E23  DDRB out
        0xA9, 0x3C, 0x8D, 0x21, 0x9E, // LDA #$3C STA $9E21  (PC → the C64's FLAG)
        0xAD, 0x2D, 0x9E, //             030B: LDA $9E2D
        0x29, 0x10, //                   AND #$10
        0xF0, 0xF9, //                   BEQ $030B
        0x8D, 0x00, 0x07, //             STA $0700
        0xA9, 0xFF, 0x8D, 0x22, 0x9E, // LDA #$FF STA $9E22  DDRA out
        0xA9, 0x01, 0x8D, 0x20, 0x9E, // LDA #$01 STA $9E20  port A
        0xA9, 0x77, 0x8D, 0x00, 0x81, // LDA #$77 STA $8100  the RAM takes it, hidden
        0x4C, 0x24, 0x03, //             JMP *
    ];
    let c64 = [
        0x78, //                         SEI
        0xA9, 0x00, 0x8D, 0x03, 0xDD, // LDA #$00 STA $DD03  DDRB in
        0xAD, 0x0D, 0xDD, //             C006: LDA $DD0D
        0x29, 0x10, //                   AND #$10
        0xF0, 0xF9, //                   BEQ $C006
        0xAD, 0x01, 0xDD, //             LDA $DD01  (PC2 → the 8520's FLAG)
        0x8D, 0xFE, 0xC0, //             STA $C0FE
        0xEE, 0xFF, 0xC0, //             INC $C0FF
        0x4C, 0x16, 0xC0, //             JMP *
    ];
    m.drive8.drive_ram_write(0x0700, 0);
    for (i, b) in prog.iter().enumerate() {
        m.drive8.drive_ram_write(0x0300 + i as u16, *b);
    }
    m.poke(0xC0FF, &[0]);
    m.poke(0xC000, &c64);
    m.c64_core.reg_pc = 0xC000;
    {
        let b = m.drive8.board_1571_mut().unwrap();
        b.core.reg_pc = 0x0300;
        b.core.reg_p |= 0x04;
    }
    run(&mut m, 20_000);
    assert_eq!(m.read_full(0xC0FF), 1, "the 8520's PC reached the C64's FLAG");
    assert_eq!(m.read_full(0xC0FE), 0x3c, "its port B is on the cable");
    assert_eq!(m.drive8.drive_peek(0x0700), 0x10, "PC2 reached the 8520's FLAG");
    assert_eq!(m.drive8.board_1571().unwrap().core.reg_pc, 0x0324, "the drive program ran");
    assert_eq!(m.drive8.drive_peek(0xa123), rom[0x2123], "port A $01: the lower bank");
    assert_eq!(m.drive8.drive_peek(0x8100), rom[0x0100], "the RAM hidden");

    // The board's RAM and 8520 ride a checkpoint.
    let bytes = m.drive8.prospeed_bytes().expect("ProSpeed fitted");
    assert_eq!(bytes[0x100], 0x77, "the hidden RAM took the write");
    m.drive8.set_speeder(SpeederKind::None).unwrap();
    assert!(m.drive8.prospeed_bytes().is_none());
    assert_eq!(m.drive8.drive_peek(0xa123), stock_a123, "the stock 1571 ROM without the board");
    m.drive8.set_speeder(SpeederKind::ProSpeed1571).unwrap();
    m.drive8.restore_prospeed_bytes(Some(&bytes)).unwrap();
    assert_eq!(m.drive8.prospeed_bytes().unwrap(), bytes);
}

#[test]
fn the_supercard_rom_sits_at_1000_in_a_1541_and_a_1571() {
    use trx64_core::drive::Board;
    use trx64_core::drive::DrivePosition;
    let rom: Vec<u8> = (0..0x2000).map(|i| (i * 13 + 5) as u8).collect();
    let mut m = Machine::new();
    let open = m.drive8.drive_peek(0x1000);
    m.drive8.set_speeder(SpeederKind::SuperCardPlus).expect("a 1541 takes it");
    assert_eq!(m.drive8.drive_peek(0x1000), open, "no ROM: the gap stays open");
    assert!(m.drive8.set_speeder_rom(Some(vec![0; 0x600])).is_err());
    m.drive8.set_speeder_rom(Some(rom.clone())).expect("an 8 KiB image");
    assert_eq!(m.drive8.drive_peek(0x1000), rom[0]);
    assert_eq!(m.drive8.drive_peek(0x17ff), rom[0x7ff]);
    assert_eq!(m.drive8.drive_peek(0x0fff), m.drive8.drive_peek(0x07ff), "below: the RAM mirror");

    // The board goes with the drive to a 1571.
    m.set_drive_power(DrivePosition::A, false).unwrap();
    m.set_drive_board(DrivePosition::A, Board::B1571).expect("A off: type change");
    assert_eq!(m.drive8.speeder(), SpeederKind::SuperCardPlus);
    assert_eq!(m.drive8.drive_peek(0x1000), rom[0]);
    assert_eq!(m.drive8.drive_peek(0x1234), rom[0x234]);
    m.drive8.set_ram_expansion(0x04).expect("a 1571 takes RAM at $6000");
    assert!(m.drive8.set_speeder(SpeederKind::ProfDosR3R4).is_err(), "no ProfDOS board in a 1571");
    m.drive8.set_speeder(SpeederKind::None).unwrap();
    assert_ne!(m.drive8.drive_peek(0x1000), rom[0]);
    m.drive8.set_speeder(SpeederKind::SuperCardPlus).unwrap();
    m.drive8.set_speeder_rom(Some(rom.clone())).unwrap();
    assert_eq!(m.drive8.drive_peek(0x1000), rom[0], "refitted, with its ROM");

    // The 1541's CPU: LDA $1123 / STA $10 / JMP *.
    let Some(dir) = rom_dir() else { return };
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    run(&mut m, 2_500_000);
    m.drive8.set_speeder(SpeederKind::SuperCardPlus).expect("board");
    m.drive8.set_speeder_rom(Some(rom.clone())).expect("ROM");
    for (i, b) in [0xAD, 0x23, 0x11, 0x85, 0x10, 0x4C, 0x05, 0x03].iter().enumerate() {
        m.drive8.drive_ram_write(0x0300 + i as u16, *b);
    }
    m.drive8.core.reg_pc = 0x0300;
    m.drive8.core.reg_p |= 0x04;
    run(&mut m, 10_000);
    assert_eq!(m.drive8.drive_ram_read(0x10), rom[0x123]);
}
