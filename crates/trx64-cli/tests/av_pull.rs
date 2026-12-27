//! Part 2 smoke (automatable slice): the A/V pull path the emulator window uses.
//!
//! The window itself needs a display + manual eyeballing (see the spec's manual
//! check), but the data path it blits/plays — `pull_frame_buffer` (video) and
//! `pull_audio_drain` (audio) — is headless-testable. Boot, run a few frames, and
//! assert a real 384×272 framebuffer + a draining audio path.

use std::path::Path;

use trx64_cli::{boot_engine, default_rom_dir, Engine};

fn engine_or_skip() -> Option<Engine> {
    let rom_dir = default_rom_dir();
    if !Path::new(&rom_dir).join("kernal-901227-03.bin").exists() {
        eprintln!("[skip] av_pull: ROMs absent at {}", rom_dir.display());
        return None;
    }
    boot_engine(&rom_dir).ok()
}

#[test]
fn frame_buffer_is_full_canvas_with_content() {
    let Some(engine) = engine_or_skip() else { return };
    engine.exec_line("/power on");
    // `/power on` runs nothing (Spec 910 D8): the machine stands at the reset vector. Pump
    // ~250 frames (~4.9 M cycles) so the boot reaches READY and the screen is fully drawn.
    for _ in 0..250 {
        engine.pump_frame(19_656);
    }

    let fb = trx64_daemon::pull_frame_buffer(engine.shared_state());
    assert_eq!(fb.width, 384, "canvas width");
    assert_eq!(fb.height, 272, "canvas height");
    assert_eq!(fb.palette.len(), 48, "16 RGB triplets");
    assert_eq!(fb.indices.len(), (fb.width * fb.height) as usize, "one index per pixel");
    // Every index must be a valid 0..15 palette entry.
    assert!(fb.indices.iter().all(|&i| i < 16), "indices are 4-bit palette refs");
    // The READY screen is not a single flat colour — there is border + text + bg.
    let first = fb.indices[0];
    assert!(
        fb.indices.iter().any(|&i| i != first),
        "frame has more than one colour (real content drawn)"
    );
}

#[test]
fn audio_drain_path_is_live() {
    let Some(engine) = engine_or_skip() else { return };
    engine.exec_line("/power on");

    // First drain installs the SID capture hook + spawns the persistent render thread
    // and returns empty (no cycles elapsed yet) — that's the documented contract.
    let first = trx64_daemon::pull_audio_drain(engine.shared_state());
    assert_eq!(first.sample_rate, 44_100, "fixed reSID rate");
    assert!(first.samples.is_empty(), "first drain returns empty (no cycles yet)");

    // The real audio producer (audio.rs) drains continuously every few ms. Mirror that:
    // run cycles + drain in a loop and assert PCM flows at the expected rate. The very
    // first window's hand-off can race the render thread's poll, so allow a few drains
    // to reach steady state (this is exactly what the cpal producer thread does).
    let mut total = 0usize;
    for _ in 0..6 {
        for _ in 0..10 {
            engine.pump_frame(19_656);
        }
        std::thread::sleep(std::time::Duration::from_millis(60));
        total += trx64_daemon::pull_audio_drain(engine.shared_state()).samples.len();
    }
    // ~60 frames of real cycles ≈ >1s of audio → many thousands of mono i16 samples.
    assert!(total > 4_000, "audio drain produced steady PCM after running (got {total})");
}

/// Fork, P2b — a `$D418` sample player is heard. The writes of a window used to be replayed
/// all at its start, so a register written thousands of times a second kept only its last
/// value per window. Here a loop toggles the volume between 15 and 0 every ~100 cycles (a
/// ~5 kHz square wave, the way a 4-bit sample player drives it): the PCM must swing at that
/// rate, not at the rate the host drains audio.
#[test]
fn a_d418_sample_player_is_heard() {
    let Some(engine) = engine_or_skip() else { return };
    let (per_sec, swing) = d418_square_wave(&engine, &[]);
    assert!(per_sec > 5_000.0, "the volume square wave comes through: {per_sec:.0} mean crossings/s");
    assert!(swing > 1_000, "and is loud: swing {swing}");
}

/// Loading a snapshot moves the machine's clock. That is not time that passed: the next
/// drains must give the audio of the frames run since, not of the minutes the clock jumped
/// over (which left the sound dead, and each drain waiting, until reSID was through them).
#[test]
fn a_snapshot_load_does_not_queue_the_time_it_jumped_over() {
    let Some(engine) = engine_or_skip() else { return };
    let snap = std::env::temp_dir().join(format!("trx64_av_pull_{}.c64re", std::process::id()));
    engine.exec_line("/power on");
    for _ in 0..500 {
        engine.pump_frame(19_656);
    }
    let r = engine.exec_line(&format!("/dump {}", snap.display()));
    assert!(r.output.contains("dumped"), "{}", r.output);
    engine.exec_line("/power off");
    engine.exec_line("/power on");
    let state = engine.shared_state();
    let _ = trx64_daemon::pull_audio_drain(state);
    // Forward 10 s: the load; then back to 0: a power cycle.
    for (what, cmds) in [("load", vec![format!("/restore {}", snap.display()), "/run".into()]), ("power cycle", vec!["/power off".into(), "/power on".into()])] {
        for c in &cmds {
            engine.exec_line(c);
        }
        let mut n = 0;
        for _ in 0..25 {
            assert!(engine.pump_frame(19_656) > 0, "{what}: the machine runs");
            n += trx64_daemon::pull_audio_drain(state).samples.len();
        }
        // Half a second, less the one window the jump falls in.
        assert!((20_000..=23_000).contains(&n), "{what}: 25 frames gave {n} samples");
    }
    let _ = std::fs::remove_file(snap);
}

/// An 8580's volume DAC has almost no DC offset, so the same player is faint on a C64C,
/// unless the digi boost (VICE's 8580D) feeds EXT IN (fork). Measured: swing 1714
/// without, 13457 with (the 6581: 11023).
#[test]
fn the_8580_digi_boost_makes_d418_samples_heard() {
    let Some(engine) = engine_or_skip() else { return };
    let (_, faint) = d418_square_wave(&engine, &["model c64c"]);
    assert!(faint < 3_000, "an 8580 without the boost is faint: swing {faint}");

    let Some(engine) = engine_or_skip() else { return };
    let r = engine.exec_line("digiboost on");
    assert!(r.output.contains("on"), "{}", r.output);
    let (per_sec, swing) = d418_square_wave(&engine, &["model c64c"]);
    assert!(per_sec > 5_000.0, "the boosted square wave comes through: {per_sec:.0} mean crossings/s");
    assert!(swing > 4 * faint, "and is loud: swing {swing} against {faint} without the boost");
}

/// Boot (after `setup`), run a ~5 kHz $D418 square wave player for a second and return
/// its mean crossings per second and its swing.
fn d418_square_wave(engine: &Engine, setup: &[&str]) -> (f64, i16) {
    engine.exec_line("/power on");
    for cmd in setup {
        engine.exec_line(cmd);
    }
    for _ in 0..250 {
        engine.pump_frame(19_656);
    }
    // SEI; loop: LDA #$0F; STA $D418; LDX #18; DEX; BNE; LDA #0; STA $D418; LDX #18; DEX;
    // BNE; JMP loop.
    let prog = "78 a9 0f 8d 18 d4 a2 12 ca d0 fd a9 00 8d 18 d4 a2 12 ca d0 fd 4c 01 c0";
    let r = engine.exec_line(&format!("wr c000 {prog}"));
    assert!(r.output.contains("24 byte"), "the player is in: {}", r.output);
    engine.exec_line("g c000");
    let _ = trx64_daemon::pull_audio_drain(engine.shared_state());
    let mut pcm = Vec::new();
    for _ in 0..50 {
        engine.pump_frame(19_656);
        pcm.extend(trx64_daemon::pull_audio_drain(engine.shared_state()).samples);
    }
    assert!(pcm.len() > 30_000, "about a second of audio ({} samples)", pcm.len());
    // Skip the first frames (the filters settle), then count crossings of the mean.
    let tail = &pcm[4410..];
    let mean = tail.iter().map(|&s| s as f64).sum::<f64>() / tail.len() as f64;
    let crossings = tail.windows(2).filter(|w| (w[0] as f64 - mean) * (w[1] as f64 - mean) < 0.0).count();
    let per_sec = crossings as f64 * 44_100.0 / tail.len() as f64;
    let swing = tail.iter().max().unwrap() - tail.iter().min().unwrap();
    (per_sec, swing)
}
