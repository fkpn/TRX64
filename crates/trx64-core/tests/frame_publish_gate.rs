//! Frame-exact presentation (fork, additive): `Machine::frame_publish_seq` advances once
//! per completed frame, and running `cycles_until_publish()` cycles lands just past the
//! next publish — every time, on every model's frame geometry. This is what lets a
//! frontend present each emulated frame exactly once at the model's true rate
//! (50.1246 Hz PAL, 59.826 Hz NTSC) instead of sampling `displayed` on its own timer.
//!
//! ROM-free on purpose: the VIC ticks and publishes frames whatever the CPU executes, so
//! the gate runs on a machine with no KERNAL loaded and needs no external checkout.

use trx64_core::model;
use trx64_core::{Machine, NullSink};

/// The longest 6510 instruction is 7 cycles and a badline/sprite steal can hold the CPU
/// before it, but the run stops at the first instruction boundary at/after the budget —
/// so the landing point is at most a handful of cycles past the publish.
const MAX_OVERSHOOT: u64 = 64;

fn run(m: &mut Machine, cycles: u64) {
    m.run_for_full(cycles, &mut NullSink, |_, _, _, _, _, _, _| {});
}

fn run_to_publish(m: &mut Machine) {
    let budget = m.cycles_until_publish();
    run(m, budget);
}

fn gate(model_name: &str) {
    let model = model::resolve(model_name).expect("model");
    let mut m = Machine::new_with_model(model);
    let t = m.timing();
    let frame = t.cycles_per_frame;

    // Cold start: nothing published yet, so the answer is one whole frame. The first wrap
    // is one cycle past nominal from cold (see vic.rs `frame_counter_advances_once_per_frame`),
    // so a run of exactly one frame may stop just short of it: a frontend simply calls
    // again when a tick published nothing. Within two runs the first frame is out.
    assert_eq!(m.frame_publish_seq(), 0, "{model_name}: no frame before the first run");
    assert_eq!(m.cycles_until_publish(), frame, "{model_name}: cold answer is one frame");
    run_to_publish(&mut m);
    if m.frame_publish_seq() == 0 {
        run_to_publish(&mut m);
    }
    assert_eq!(m.frame_publish_seq(), 1, "{model_name}: the cold frame published once");
    // The cold run need not end at a publish (NTSC publishes at its vsync line, early in
    // the frame), so this run is the one that lands on the boundary. Measure from there.
    run_to_publish(&mut m);
    assert_eq!(m.frame_publish_seq(), 2, "{model_name}: aligned on the second frame");

    // Steady state: every run of `cycles_until_publish()` publishes exactly one frame and
    // stops just past it; over many frames the clock advances by exactly one frame each.
    let clk0 = m.clk;
    let seq0 = m.frame_publish_seq();
    const FRAMES: u64 = 300;
    for i in 1..=FRAMES {
        let before = m.frame_publish_seq();
        let budget = m.cycles_until_publish();
        assert!(budget >= 1 && budget <= frame, "{model_name}: budget {budget} out of range");
        run(&mut m, budget);
        assert_eq!(m.frame_publish_seq(), before + 1, "{model_name}: frame {i} published once");
        assert!(
            m.vic.cycles_since_publish <= MAX_OVERSHOOT,
            "{model_name}: frame {i} ran {} cycles past the publish",
            m.vic.cycles_since_publish
        );
    }
    assert_eq!(m.frame_publish_seq() - seq0, FRAMES);
    // Drift-free: the publish points are exactly `frame` cycles apart, so after N frames
    // the clock is N frames on, give or take the (bounded, non-accumulating) overshoot.
    let advanced = m.clk - clk0;
    assert!(
        advanced.abs_diff(FRAMES * frame) <= MAX_OVERSHOOT,
        "{model_name}: {advanced} cycles for {FRAMES} frames of {frame}"
    );
}

#[test]
fn pal_publishes_once_per_frame() {
    gate("c64-pal");
    assert_eq!(model::resolve("c64-pal").unwrap().timing.cycles_per_frame, 19_656);
}

#[test]
fn ntsc_publishes_once_per_frame_on_the_wrapped_window() {
    // NTSC's display window wraps past line 0, so the publish is at the vsync line, not at
    // start-of-frame. The period is still one frame.
    gate("c64-ntsc");
    assert_eq!(model::resolve("c64-ntsc").unwrap().timing.cycles_per_frame, 17_095);
}

#[test]
fn every_model_row_publishes_once_per_frame() {
    // Every row this build can run (rows it refuses, such as ones needing ROMs or VIC
    // revisions TRX64 does not have, are not frames anyone will present).
    let runnable: Vec<&str> = model::models()
        .iter()
        .map(|m| m.name.as_str())
        .filter(|n| model::resolve(n).is_ok())
        .collect();
    assert!(runnable.len() >= 3, "expected PAL, NTSC and more: {runnable:?}");
    for name in runnable {
        gate(name);
    }
}

#[test]
fn a_counter_past_one_frame_recovers_in_one_run() {
    // A snapshot restore or model switch can leave the counter meaningless. The answer
    // then is one whole frame, which contains the next publish, after which it is exact.
    let mut m = Machine::new_with_model(model::resolve("c64-pal").unwrap());
    run_to_publish(&mut m);
    m.vic.cycles_since_publish = 1_000_000;
    assert_eq!(m.cycles_until_publish(), 19_656);
    let before = m.frame_publish_seq();
    run_to_publish(&mut m);
    assert_eq!(m.frame_publish_seq(), before + 1, "the whole-frame run holds the publish");
    // It ran on past the publish, so this run is short and lands exactly again.
    run_to_publish(&mut m);
    assert_eq!(m.frame_publish_seq(), before + 2);
    assert!(m.vic.cycles_since_publish <= MAX_OVERSHOOT, "exact again after one frame");
}

