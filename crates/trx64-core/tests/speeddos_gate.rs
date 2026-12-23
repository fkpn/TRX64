//! SpeedDOS over the user-port parallel cable (parallel.rs): a C64 with a SpeedDOS
//! KERNAL and a 1541 with the SpeedDOS DOS LOADs a 120-block file.
//!
//! With the cable the bytes are right and the load runs at the disk's own pace: the
//! file is laid out with the 1541's interleave of 10, which caps any sector-at-a-time
//! loader at about 2.7 KB/s (a stock 1541 manages about 0.4 KB/s). Without the cable
//! SpeedDOS waits on it for ever, which is what shows the bytes travel through it.
//!
//! The SpeedDOS ROMs are commercial and not in the repo. Point the test at them:
//!
//!   TRX64_ROM_DIR=<stock ROMs> TRX64_SPEEDDOS_KERNAL=<8 KiB KERNAL>
//!   TRX64_SPEEDDOS_DOS=<16/32 KiB 1541 DOS>
//!   cargo test --release -p trx64-core --test speeddos_gate -- --nocapture
//!
//! Without them the tests print `[skip]` and pass.

use std::path::{Path, PathBuf};

use trx64_core::drive::{DiskImage, DiskKind};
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
        eprintln!("[skip] speeddos_gate: no stock ROMs at {} (set TRX64_ROM_DIR)", d.display());
        None
    }
}

fn speeddos() -> Option<(Vec<u8>, Vec<u8>)> {
    let k = std::env::var_os("TRX64_SPEEDDOS_KERNAL")?;
    let d = std::env::var_os("TRX64_SPEEDDOS_DOS")?;
    Some((std::fs::read(k).ok()?, std::fs::read(d).ok()?))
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
    d[b + 0x90..b + 0x98].copy_from_slice(b"SPEEDDOS");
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

/// Boot (optionally on the given KERNAL + DOS and with the cable), load, and return the
/// machine and the C64 cycles the load took (`None` = did not finish in `limit`).
fn load(dir: &Path, roms: Option<&(Vec<u8>, Vec<u8>)>, cable: bool, limit: u64) -> (Machine, Option<u64>) {
    let mut m = Machine::new();
    m.boot_from_dir(dir).expect("boot ROMs");
    if let Some((k, dos)) = roms {
        m.set_kernal_bytes(k).expect("an 8 KiB KERNAL");
        m.cold_reset();
        m.drive8.set_rom_1541(dos).expect("a 16/32 KiB DOS");
        m.drive8.power_on_reset();
    }
    if cable {
        m.drive8.set_parallel_cable(ParallelCableKind::Standard);
    }
    m.drive8.attach_disk(DiskImage { kind: DiskKind::D64, bytes: d64(), backing_path: None, read_only: false });
    run(&mut m, 4_000_000); // boot to READY, the drive's reset and the disk spin-up
    m.poke(0xC040, b"TESTFILE");
    m.poke(DONE, &[0]);
    m.poke(0xC000, &loader());
    m.c64_core.reg_pc = 0xC000;
    let start = m.clk;
    let step = 100_000;
    while m.clk - start < limit {
        run(&mut m, step);
        if m.read_full(DONE) != 0 {
            let took = m.clk - start;
            return (m, Some(took));
        }
    }
    (m, None)
}

fn assert_loaded(m: &Machine) {
    let p = payload();
    for (i, b) in p.iter().enumerate() {
        let a = LOAD_ADDR as usize + i;
        assert_eq!(m.read_full(a as u16), *b, "byte at ${a:04X}");
    }
}

#[test]
fn speeddos_loads_over_the_cable_at_the_disks_pace() {
    let Some(dir) = rom_dir() else { return };
    let Some(roms) = speeddos() else {
        eprintln!("[skip] speeddos_gate: set TRX64_SPEEDDOS_KERNAL and TRX64_SPEEDDOS_DOS");
        return;
    };
    let (m, took) = load(&dir, Some(&roms), true, 60_000_000);
    let took = took.expect("the SpeedDOS load finishes");
    assert_loaded(&m);
    let secs = took as f64 / 985_248.0;
    let rate = (BLOCKS * 254) as f64 / secs;
    eprintln!("{BLOCKS} blocks over the cable: {secs:.2} s, {rate:.0} B/s");
    assert!(rate > 1_800.0, "the cable load runs near the interleave-10 limit (got {rate:.0} B/s)");
}

#[test]
fn speeddos_without_the_cable_waits_for_it() {
    let Some(dir) = rom_dir() else { return };
    let Some(roms) = speeddos() else {
        eprintln!("[skip] speeddos_gate: set TRX64_SPEEDDOS_KERNAL and TRX64_SPEEDDOS_DOS");
        return;
    };
    let (_, took) = load(&dir, Some(&roms), false, 20_000_000);
    assert_eq!(took, None, "no cable: the transfer never completes");
}
