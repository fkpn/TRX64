//! The 1541 RAM expansion (VICE `Drive8RAM2000` … `RAMA000`, memiec.c `memiec_init`): an
//! enabled 8 KB bank replaces the whole block it covers — the RAM and VIA mirrors below
//! $8000, the DOS ROM above — and its bytes ride the checkpoint.
//!
//! Needs the stock ROMs: `TRX64_ROM_DIR` (or the repo's default ROM directory) with the
//! KERNAL, BASIC, CHARGEN and a 1541 DOS; without them the tests print `[skip]`.

use std::path::PathBuf;

use trx64_core::c64re_snapshot::{capture_runtime_checkpoint, restore_runtime_checkpoint};
use trx64_core::drive::{parse_ram_expansion, ram_expansion_name};
use trx64_core::{Machine, NullSink};

const DEFAULT_ROM_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../C64ReverseEngineeringMCP/resources/roms");

fn rom_dir() -> Option<PathBuf> {
    let d = std::env::var_os("TRX64_ROM_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(DEFAULT_ROM_DIR));
    let ok = ["kernal-901227-03.bin", "basic-901226-01.bin", "chargen-901225-01.bin"].iter().all(|f| d.join(f).exists())
        && (d.join("dos1541-325302-01+901229-05.bin").exists() || d.join("1541.bin").exists());
    if ok {
        Some(d)
    } else {
        eprintln!("[skip] drive_ram_expansion_gate: no ROMs at {} (set TRX64_ROM_DIR)", d.display());
        None
    }
}

fn run(m: &mut Machine, cycles: u64) {
    m.run_for_full(cycles, &mut NullSink, |_, _, _, _, _, _, _| {});
}

const DRIVE_CODE: u16 = 0x0300;
/// Bank masks: bit 0 $2000 … bit 4 $A000.
const BANK_2000: u8 = 0x01;
const BANK_8000: u8 = 0x08;

/// The drive's probe, at $0300 with IRQs masked; results at $0500-$0502.
fn drive_program() -> Vec<u8> {
    vec![
        0xA9, 0x5A, 0x8D, 0x00, 0x80, // LDA #$5A  STA $8000
        0xAD, 0x00, 0x80, 0x8D, 0x00, 0x05, // LDA $8000  STA $0500   RAM, or the ROM byte
        0xA9, 0x77, 0x8D, 0x03, 0x38, // LDA #$77  STA $3803   RAM, or the VIA1 DDRA mirror
        0xAD, 0x03, 0x38, 0x8D, 0x01, 0x05, // LDA $3803  STA $0501
        0xA9, 0xA5, 0x8D, 0x00, 0x24, // LDA #$A5  STA $2400   RAM, or the $0400 mirror
        0xAD, 0x00, 0x04, 0x8D, 0x02, 0x05, // LDA $0400  STA $0502
        0x4C, 0x22, 0x03, // JMP $0322 (here)
    ]
}

/// Boot, fit `mask`, run the probe. Returns the machine and the stock ROM byte at $8000.
fn probe(mask: u8) -> Option<(Machine, u8)> {
    let dir = rom_dir()?;
    let mut m = Machine::new();
    m.boot_from_dir(&dir).expect("boot ROMs");
    run(&mut m, 2_500_000);
    let rom_8000 = m.drive8.drive_peek(0x8000);
    m.drive8.set_ram_expansion(mask).expect("a 1541 takes the banks");
    assert_eq!(m.drive8.ram_expansion(), mask);
    for (i, b) in drive_program().iter().enumerate() {
        m.drive8.drive_ram_write(DRIVE_CODE + i as u16, *b);
    }
    m.drive8.drive_ram_write(0x0400, 0x00);
    m.drive8.core.reg_pc = DRIVE_CODE;
    m.drive8.core.reg_p |= 0x04;
    run(&mut m, 20_000);
    Some((m, rom_8000))
}

#[test]
fn without_the_expansion_the_stock_map_stands() {
    let Some((m, rom_8000)) = probe(0) else { return };
    assert_eq!(m.drive8.drive_ram_read(0x0500), rom_8000, "$8000 is ROM and ignores the store");
    assert_eq!(m.drive8.drive_peek(0x1803), 0x77, "the store to $3803 reached VIA1's DDRA through the mirror");
    assert_eq!(m.drive8.drive_ram_read(0x0502), 0xA5, "$2400 mirrors $0400");
}

#[test]
fn an_enabled_bank_replaces_the_whole_8k_block() {
    let Some((m, rom_8000)) = probe(BANK_2000 | BANK_8000) else { return };
    assert_eq!(m.drive8.drive_ram_read(0x0500), 0x5A, "$8000 is RAM");
    assert_eq!(m.drive8.drive_ram_read(0x0501), 0x77, "$3803 is RAM: the VIA mirror is gone");
    assert_ne!(m.drive8.drive_peek(0x1803), 0x77, "and VIA1 never saw the store");
    assert_eq!(m.drive8.drive_ram_read(0x0502), 0x00, "$2400 no longer reaches $0400");
    assert_eq!(m.drive8.drive_peek(0x8000), 0x5A, "the monitor peek sees the bank");
    assert_eq!(m.drive8.drive_peek(0x3803), 0x77);
    assert_ne!(rom_8000, 0x5A, "(the probe byte differs from the ROM's)");
    // $C000-$FFFF stays the DOS: the drive went on running from it to get here.
}

#[test]
fn the_expansion_rides_a_checkpoint_and_a_power_cycle_clears_it() {
    let Some((mut m, _)) = probe(BANK_2000 | BANK_8000) else { return };
    let cp = capture_runtime_checkpoint(&m, "", "", None, None, None, None);
    assert!(serde_json::to_string(&cp["drivePart"]).unwrap().contains("ramExpansion"));

    let dir = rom_dir().unwrap();
    let mut m2 = Machine::new();
    m2.boot_from_dir(&dir).expect("boot ROMs");
    restore_runtime_checkpoint(&mut m2, &cp).expect("restore");
    assert_eq!(m2.drive8.ram_expansion(), BANK_2000 | BANK_8000, "the banks come back fitted");
    assert_eq!(m2.drive8.drive_peek(0x8000), 0x5A, "with their bytes");
    assert_eq!(m2.drive8.drive_peek(0x3803), 0x77);

    // A checkpoint from before the expansion: no part field, no bytes → no banks.
    let mut old = cp.clone();
    old["drivePart"].as_object_mut().unwrap().remove("ramExpansion");
    old.as_object_mut().unwrap().remove("driveRamExpansion");
    restore_runtime_checkpoint(&mut m2, &old).expect("restore old");
    assert_eq!(m2.drive8.ram_expansion(), 0);

    // Power: the board stays fitted, its RAM comes up zeroed.
    m.drive8.set_power(false);
    m.drive8.set_power(true);
    assert_eq!(m.drive8.ram_expansion(), BANK_2000 | BANK_8000);
    assert_eq!(m.drive8.drive_peek(0x8000), 0x00);
}

#[test]
fn bank_lists_parse_and_print() {
    assert_eq!(parse_ram_expansion("8000"), Ok(BANK_8000));
    assert_eq!(parse_ram_expansion("$2000,0x4000 6000"), Ok(0x07));
    assert_eq!(parse_ram_expansion("A000"), Ok(0x10));
    assert_eq!(parse_ram_expansion("off"), Ok(0));
    assert!(parse_ram_expansion("c000").is_err());
    assert_eq!(ram_expansion_name(0), "none");
    assert_eq!(ram_expansion_name(0x19), "2000,8000,a000");
    let mut m = Machine::new();
    assert!(m.drive8.set_ram_expansion(0x20).is_err(), "only five banks");
}
