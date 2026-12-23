//! Gamepad probe (fork, P2a): boot the machine, start the gamepad thread, and for a few
//! seconds print what the C64's control ports see whenever it changes. No window.
//!
//!   cargo run --release -p trx64-cli --example pad_probe -- --rom-dir <roms> [--seconds 15]

use std::path::PathBuf;
use std::time::{Duration, Instant};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let rom_dir = arg(&args, "--rom-dir").map(PathBuf::from).unwrap_or_else(trx64_cli::default_rom_dir);
    let seconds: u64 = arg(&args, "--seconds").and_then(|s| s.parse().ok()).unwrap_or(15);
    let engine = trx64_cli::boot_engine(&rom_dir).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    let pads = trx64_cli::gamepad::start(engine.clone());
    std::thread::sleep(Duration::from_millis(500));
    println!("{}\n", engine.exec_line("/pad").output);
    println!("move the d-pad / stick and press buttons for {seconds} s …");

    // `session/input_status`: what the C64's control ports and keyboard see right now.
    let show = |j: &serde_json::Value| {
        ["up", "down", "left", "right", "fire"]
            .iter()
            .zip(["U", "D", "L", "R", "F"])
            .map(|(k, c)| if j[*k].as_bool().unwrap_or(false) { c } else { "." })
            .collect::<String>()
    };
    let until = Instant::now() + Duration::from_secs(seconds);
    let mut last = String::new();
    while Instant::now() < until {
        let v = engine.rpc("session/input_status", serde_json::json!({})).unwrap_or_default();
        let line = format!("port1 {}  port2 {}  keys {}", show(&v["joystick1"]), show(&v["joystick2"]), v["pressed"]);
        if line != last {
            println!("{:>7.3}s  {line}", (Instant::now() + Duration::from_secs(seconds) - until).as_secs_f64());
            last = line;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    println!("\n{}", engine.exec_line("/pad").output);
    let _ = engine.exec_line("/quit");
    if let Some(h) = pads {
        let _ = h.join();
    }
}
