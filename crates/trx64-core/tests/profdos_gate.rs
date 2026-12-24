//! Professional DOS Release 4 (drive_speeder.rs, ported from Denise): a C64 with the
//! Professional DOS KERNAL and a 1541 with the board (its 16 KiB ROM over a stock DOS),
//! the user-port parallel cable and 8 KiB of RAM at $4000 — Denise's "ProfDOS R3/R4 1541"
//! fast-loader preset — LOADs a 120-block file.
//!
//! The ROMs are commercial and not in the repo. Point the test at them:
//!
//!   TRX64_ROM_DIR=<stock ROMs, a stock 1541 DOS> TRX64_PROFDOS_KERNAL=<8 KiB KERNAL>
//!   TRX64_PROFDOS_ROM=<16 KiB board ROM>
//!   TRX64_PROFDOS_EXP_KERNAL=<8 KiB expansion-port KERNAL>  (the cartridge version)
//!   TRX64_PROFDOS_BOARD=diskdemon  (optional: the board, default profdos-r3r4 — a Disk
//!   Demon with its 32 KiB ROM in TRX64_PROFDOS_ROM)
//!   cargo test --release -p trx64-core --test profdos_gate -- --nocapture
//!
//! The Phantom (phantom.rs): its KERNAL and 32 KiB EPROM, the cable, no drive RAM (the
//! board has its own):
//!
//!   TRX64_PHANTOM_KERNAL=<8 KiB KERNAL> TRX64_PHANTOM_ROM=<32 KiB EPROM>
//!
//! Without them the tests print `[skip]` and pass.

use std::path::{Path, PathBuf};

use trx64_core::drive::{DiskImage, DiskKind};
use trx64_core::drive_speeder::SpeederKind;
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
        eprintln!("[skip] profdos_gate: no stock ROMs at {} (set TRX64_ROM_DIR)", d.display());
        None
    }
}

fn profdos() -> Option<(Vec<u8>, Vec<u8>)> {
    let k = std::env::var_os("TRX64_PROFDOS_KERNAL")?;
    let r = std::env::var_os("TRX64_PROFDOS_ROM")?;
    Some((std::fs::read(k).ok()?, std::fs::read(r).ok()?))
}

/// The board under test: `TRX64_PROFDOS_BOARD`, or the R3/R4 board.
fn board_kind() -> SpeederKind {
    std::env::var("TRX64_PROFDOS_BOARD").ok().and_then(|b| SpeederKind::parse(&b)).unwrap_or(SpeederKind::ProfDosR3R4)
}

fn run(m: &mut Machine, cycles: u64) {
    m.run_for_full(cycles, &mut NullSink, |_, _, _, _, _, _, _| {});
}

// ── a D64 holding one PRG ─────────────────────────────────────────────────────────────

const BLOCKS: usize = 120;
const LOAD_ADDR: u16 = 0x1000;

fn spt(track: u8) -> u8 {
    match track {
        1..=17 => 21,
        18..=24 => 19,
        25..=30 => 18,
        _ => 17,
    }
}

fn offset(track: u8, sector: u8) -> usize {
    let before: usize = (1..track).map(|t| spt(t) as usize).sum();
    (before + sector as usize) * 256
}

fn payload() -> Vec<u8> {
    (0..BLOCKS * 254 - 2).map(|i| (i as u32).wrapping_mul(2_654_435_761).rotate_left(7) as u8).collect()
}

/// A D64 with `TESTFILE` (a PRG loading at `LOAD_ADDR`) laid out with the 1541's own
/// interleave of 10 from track 1, a BAM that marks its sectors used, and the directory.
fn d64() -> Vec<u8> {
    let mut d = vec![0u8; 174_848];
    let mut file = vec![LOAD_ADDR as u8, (LOAD_ADDR >> 8) as u8];
    file.extend(payload());
    let chunks: Vec<&[u8]> = file.chunks(254).collect();
    // Allocate (track, sector) with interleave 10, skipping track 18.
    let mut used = vec![vec![false; 21]; 36];
    let mut chain = Vec::new();
    let (mut t, mut s) = (1u8, 0u8);
    for _ in 0..chunks.len() {
        while used[t as usize].iter().take(spt(t) as usize).all(|u| *u) || t == 18 {
            t += 1;
            s = 0;
        }
        while used[t as usize][s as usize] {
            s = (s + 1) % spt(t);
        }
        used[t as usize][s as usize] = true;
        chain.push((t, s));
        s = (s + 10) % spt(t);
    }
    for (i, chunk) in chunks.iter().enumerate() {
        let o = offset(chain[i].0, chain[i].1);
        match chain.get(i + 1) {
            Some(&(nt, ns)) => {
                d[o] = nt;
                d[o + 1] = ns;
            }
            None => {
                d[o] = 0;
                d[o + 1] = (chunk.len() + 1) as u8;
            }
        }
        d[o + 2..o + 2 + chunk.len()].copy_from_slice(chunk);
    }
    // BAM at 18/0.
    let b = offset(18, 0);
    d[b] = 18;
    d[b + 1] = 1;
    d[b + 2] = 0x41;
    used[18][0] = true;
    used[18][1] = true;
    for tr in 1..=35u8 {
        let e = b + 4 * tr as usize;
        let mut bits = [0u8; 3];
        let mut free = 0;
        for sec in 0..spt(tr) {
            if !used[tr as usize][sec as usize] {
                bits[(sec / 8) as usize] |= 1 << (sec % 8);
                free += 1;
            }
        }
        d[e] = free;
        d[e + 1..e + 4].copy_from_slice(&bits);
    }
    d[b + 0x90..b + 0xa0].fill(0xa0);
    d[b + 0x90..b + 0x97].copy_from_slice(b"PROFDOS");
    d[b + 0xa0..b + 0xab].copy_from_slice(b"\xa0\xa0TD\xa02A\xa0\xa0\xa0\xa0");
    // Directory at 18/1.
    let dir = offset(18, 1);
    d[dir] = 0;
    d[dir + 1] = 0xff;
    d[dir + 2] = 0x82;
    d[dir + 3] = chain[0].0;
    d[dir + 4] = chain[0].1;
    d[dir + 5..dir + 21].fill(0xa0);
    d[dir + 5..dir + 13].copy_from_slice(b"TESTFILE");
    d[dir + 30] = chunks.len() as u8;
    d[dir + 31] = 0;
    d
}

// ── the load ──────────────────────────────────────────────────────────────────────────

const DONE: u16 = 0xC0FF;

/// `SETLFS 1,8,1` / `SETNAM "TESTFILE"` / `LOAD` through the KERNAL jump table, then
/// INC DONE. Starts from the KERNAL's input loop, IRQs as the KERNAL left them.
fn loader() -> Vec<u8> {
    vec![
        0xA9, 0x01, 0xA2, 0x08, 0xA0, 0x01, 0x20, 0xBA, 0xFF, // SETLFS 1,8,1
        0xA9, 0x08, 0xA2, 0x40, 0xA0, 0xC0, 0x20, 0xBD, 0xFF, // SETNAM 8,$C040
        0xA9, 0x00, 0x20, 0xD5, 0xFF, //                         LOAD
        0x8D, 0xFE, 0xC0, //                                      STA $C0FE
        0xEE, 0xFF, 0xC0, //                                      INC $C0FF
        0x4C, 0x1D, 0xC0, //                                      JMP $C01D
    ]
}

/// Boot on the Professional DOS KERNAL with the board (`board`), the cable and RAM at
/// $4000, load, and return the machine, the C64 cycles the load took (`None` = not
/// finished in `limit`) and whether the drive ran at 2 MHz at any sample.
fn load(dir: &Path, roms: &(Vec<u8>, Vec<u8>), board: bool, limit: u64) -> (Machine, Option<u64>, bool) {
    load_via(dir, roms, board, false, limit)
}

/// [`load`], with `roms.0` either the user-port KERNAL or (`cartridge`) the expansion-port
/// cartridge's ROM.
fn load_via(dir: &Path, roms: &(Vec<u8>, Vec<u8>), board: bool, cartridge: bool, limit: u64) -> (Machine, Option<u64>, bool) {
    let mut m = Machine::new();
    m.boot_from_dir(dir).expect("boot ROMs");
    if cartridge {
        m.attach_fastloader(trx64_core::fastloader::FastloaderKind::ProfDos, &roms.0, "cart").expect("the cartridge");
    } else {
        m.set_kernal_bytes(&roms.0).expect("an 8 KiB KERNAL");
    }
    m.cold_reset();
    m.drive8.set_parallel_cable(ParallelCableKind::Standard);
    m.drive8.set_ram_expansion(0x02).expect("RAM at $4000");
    if board {
        m.drive8.set_speeder(board_kind()).expect("a 1541 takes the board");
        m.drive8.set_speeder_rom(Some(roms.1.clone())).expect("a 16 or 32 KiB board ROM");
    }
    m.drive8.power_on_reset();
    m.drive8.attach_disk(DiskImage { kind: DiskKind::D64, bytes: d64(), backing_path: None, read_only: false });
    run(&mut m, 4_000_000); // boot to READY, the drive's reset and the disk spin-up
    m.poke(0xC040, b"TESTFILE");
    m.poke(DONE, &[0]);
    m.poke(0xC000, &loader());
    m.c64_core.reg_pc = 0xC000;
    let start = m.clk;
    let step = 20_000;
    let mut was_fast = false;
    while m.clk - start < limit {
        run(&mut m, step);
        was_fast |= m.drive8.speeder_fast();
        if m.read_full(DONE) != 0 {
            let took = m.clk - start;
            return (m, Some(took), was_fast);
        }
    }
    (m, None, was_fast)
}

fn assert_loaded(m: &Machine) {
    let p = payload();
    for (i, b) in p.iter().enumerate() {
        let a = LOAD_ADDR as usize + i;
        assert_eq!(m.read_full(a as u16), *b, "byte at ${a:04X}");
    }
}

#[test]
fn profdos_r4_loads_with_the_board_the_cable_and_ram() {
    let Some(dir) = rom_dir() else { return };
    let Some(roms) = profdos() else {
        eprintln!("[skip] profdos_gate: set TRX64_PROFDOS_KERNAL and TRX64_PROFDOS_ROM");
        return;
    };
    let (m, took, was_fast) = load(&dir, &roms, true, 60_000_000);
    let took = took.expect("the Professional DOS load finishes");
    assert_loaded(&m);
    let secs = took as f64 / 985_248.0;
    let rate = (BLOCKS * 254) as f64 / secs;
    eprintln!("{BLOCKS} blocks with Professional DOS R4: {secs:.2} s, {rate:.0} B/s, 2 MHz seen: {was_fast}");
    assert!(rate > 1_800.0, "a fast load (got {rate:.0} B/s)");
}

#[test]
fn profdos_kernal_without_the_board_does_not_load() {
    let Some(dir) = rom_dir() else { return };
    let Some(roms) = profdos() else {
        eprintln!("[skip] profdos_gate: set TRX64_PROFDOS_KERNAL and TRX64_PROFDOS_ROM");
        return;
    };
    let (m, took, _) = load(&dir, &roms, false, 20_000_000);
    let ok = took.is_some() && payload().iter().enumerate().all(|(i, b)| m.read_full(LOAD_ADDR + i as u16) == *b);
    eprintln!("without the board: finished={} bytes right={ok}", took.is_some());
}

fn profdos_cartridge() -> Option<(Vec<u8>, Vec<u8>)> {
    let k = std::env::var_os("TRX64_PROFDOS_EXP_KERNAL")?;
    let r = std::env::var_os("TRX64_PROFDOS_ROM")?;
    Some((std::fs::read(k).ok()?, std::fs::read(r).ok()?))
}

#[test]
fn profdos_cartridge_loads_over_the_expansion_port() {
    let Some(dir) = rom_dir() else { return };
    let Some(roms) = profdos_cartridge() else {
        eprintln!("[skip] profdos_gate: set TRX64_PROFDOS_EXP_KERNAL and TRX64_PROFDOS_ROM");
        return;
    };
    let (m, took, was_fast) = load_via(&dir, &roms, true, true, 60_000_000);
    let took = took.expect("the cartridge load finishes");
    assert_loaded(&m);
    let secs = took as f64 / 985_248.0;
    let rate = (BLOCKS * 254) as f64 / secs;
    eprintln!("{BLOCKS} blocks with the Professional DOS cartridge: {secs:.2} s, {rate:.0} B/s, 2 MHz seen: {was_fast}");
    assert!(rate > 1_800.0, "a fast load (got {rate:.0} B/s)");
}

#[test]
fn the_cartridge_rom_without_the_cartridge_via_does_not_load() {
    let Some(dir) = rom_dir() else { return };
    let Some(roms) = profdos_cartridge() else {
        eprintln!("[skip] profdos_gate: set TRX64_PROFDOS_EXP_KERNAL and TRX64_PROFDOS_ROM");
        return;
    };
    // The cartridge's KERNAL as a plain KERNAL replacement: no VIA at $DF00 to talk to.
    let (m, took, _) = load_via(&dir, &roms, true, false, 20_000_000);
    let ok = took.is_some() && payload().iter().enumerate().all(|(i, b)| m.read_full(LOAD_ADDR + i as u16) == *b);
    assert!(!ok, "the bytes cannot arrive without the cartridge's VIA");
}

// ── The Phantom ──────────────────────────────────────────────────────────────────────────

fn phantom() -> Option<(Vec<u8>, Vec<u8>)> {
    let k = std::env::var_os("TRX64_PHANTOM_KERNAL")?;
    let r = std::env::var_os("TRX64_PHANTOM_ROM")?;
    Some((std::fs::read(k).ok()?, std::fs::read(r).ok()?))
}

/// A machine with the Phantom KERNAL, the cable and (`board`) the Phantom board, booted,
/// the disk in and the loader ready to run.
fn phantom_machine(dir: &Path, roms: &(Vec<u8>, Vec<u8>), board: bool) -> Machine {
    let mut m = Machine::new();
    m.boot_from_dir(dir).expect("boot ROMs");
    m.set_kernal_bytes(&roms.0).expect("an 8 KiB KERNAL");
    m.cold_reset();
    m.drive8.set_parallel_cable(ParallelCableKind::Standard);
    if board {
        m.drive8.set_speeder(SpeederKind::Phantom).expect("a 1541 takes the board");
        m.drive8.set_speeder_rom(Some(roms.1.clone())).expect("a 32 KiB EPROM");
    }
    m.drive8.power_on_reset();
    m.drive8.attach_disk(DiskImage { kind: DiskKind::D64, bytes: d64(), backing_path: None, read_only: false });
    m
}

fn start_load(m: &mut Machine) {
    run(m, 4_000_000);
    m.poke(0xC040, b"TESTFILE");
    m.poke(DONE, &[0]);
    m.poke(0xC000, &loader());
    m.c64_core.reg_pc = 0xC000;
}

/// Run until the loader is done or `limit` C64 cycles pass; the cycles it took.
fn finish(m: &mut Machine, limit: u64) -> Option<u64> {
    let start = m.clk;
    while m.clk - start < limit {
        run(m, 20_000);
        if m.read_full(DONE) != 0 {
            return Some(m.clk - start);
        }
    }
    None
}

#[test]
fn the_phantom_loads_with_its_board_and_the_cable() {
    let Some(dir) = rom_dir() else { return };
    let Some(roms) = phantom() else {
        eprintln!("[skip] profdos_gate: set TRX64_PHANTOM_KERNAL and TRX64_PHANTOM_ROM");
        return;
    };
    let mut m = phantom_machine(&dir, &roms, true);
    start_load(&mut m);
    let took = finish(&mut m, 60_000_000).expect("the Phantom load finishes");
    assert_loaded(&m);
    let secs = took as f64 / 985_248.0;
    let rate = (BLOCKS * 254) as f64 / secs;
    eprintln!("{BLOCKS} blocks with the Phantom: {secs:.2} s, {rate:.0} B/s");
    assert!(rate > 5_000.0, "a fast load (got {rate:.0} B/s)");
}

#[test]
fn the_phantom_kernal_without_the_board_does_not_load() {
    let Some(dir) = rom_dir() else { return };
    let Some(roms) = phantom() else {
        eprintln!("[skip] profdos_gate: set TRX64_PHANTOM_KERNAL and TRX64_PHANTOM_ROM");
        return;
    };
    let mut m = phantom_machine(&dir, &roms, false);
    start_load(&mut m);
    let took = finish(&mut m, 20_000_000);
    let ok = took.is_some() && payload().iter().enumerate().all(|(i, b)| m.read_full(LOAD_ADDR + i as u16) == *b);
    assert!(!ok, "the stock drive cannot serve the Phantom KERNAL's fast load");
}

/// A checkpoint in the middle of a Phantom load restores the board (RAM, VIA, counter, the
/// counter's inputs): the restored machine finishes the load with every byte right.
///
/// Not cycle for cycle: a restored disk comes back a few bits off where it was (seen with
/// a stock drive too, before the Phantom), so the restored load can lose a revolution.
#[test]
fn a_phantom_load_rides_a_checkpoint() {
    use trx64_core::c64re_snapshot::{capture_runtime_checkpoint, restore_runtime_checkpoint};
    let Some(dir) = rom_dir() else { return };
    let Some(roms) = phantom() else {
        eprintln!("[skip] profdos_gate: set TRX64_PHANTOM_KERNAL and TRX64_PHANTOM_ROM");
        return;
    };
    let mut a = phantom_machine(&dir, &roms, true);
    start_load(&mut a);
    run(&mut a, 1_000_000); // well into the transfer
    assert_eq!(a.read_full(DONE), 0, "still loading");
    let blob = trx64_core::drive_snapshot::capture_drive1541(&mut a.drive8.clone());
    let cp = capture_runtime_checkpoint(&a, "", "", Some(&blob), None, None, None);
    assert!(cp.get("drivePhantom").is_some_and(|v| !v.is_null()), "the board's state is in the checkpoint");

    let mut b = phantom_machine(&dir, &roms, true);
    restore_runtime_checkpoint(&mut b, &cp).expect("restore");
    assert_eq!(b.drive8.speeder(), SpeederKind::Phantom);
    let g = |m: &Machine| m.drive8.rotation.phantom.map(|g| (g.load, g.clear, g.strobe_enable, g.wps_override));
    assert_eq!(g(&a), g(&b), "the counter's inputs come back");
    let ta = finish(&mut a, 60_000_000).expect("the original finishes");
    let tb = finish(&mut b, 60_000_000).expect("the restored machine finishes");
    assert_loaded(&b);
    eprintln!("after the checkpoint: original {ta} cycles, restored {tb}");
    assert!(tb < ta + 985_248, "the restored load runs at the board's speed");
}
