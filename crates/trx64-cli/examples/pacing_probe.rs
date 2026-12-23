//! Pacing probe (fork, P1): open the GPU emulator window for a few seconds, then print
//! what `/display` measured — adapter, present mode, emulated and presented frame
//! intervals, audio buffer — and exit. No cockpit, no terminal UI.
//!
//!   cargo run --release -p trx64-cli --example pacing_probe -- --rom-dir <roms> [--seconds 10]
//!       [--sync vrr|vsync|timer] [--model c64-ntsc] [--backend auto|dx12|vulkan]
//!       [--fullscreen borderless|exclusive] [--toggle-after S] [--list-modes]
//!       [--shader preset.slangp] [--shader-param NAME=VALUE]… [--shader-save out.slangp]
//!
//! `--toggle-after S` flips fullscreen on/off S seconds in (as Alt+Enter does); with
//! `--fullscreen K` it starts windowed, so the switch into K happens at run time.
//!
//! On a G-Sync/FreeSync display in `vrr` mode, "shown" should read ~19.950 ms (50.125 Hz)
//! for PAL and ~16.715 ms (59.826 Hz) for NTSC, with a spread well under a millisecond.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

use trx64_cli::display::RendererKind;
use trx64_cli::gpu_window::GpuWindow;
use trx64_cli::pacer::PaceMode;
use trx64_cli::Engine;

#[derive(Debug, Clone, Copy)]
enum Ev {
    FrameReady,
}

struct Probe {
    engine: Engine,
    proxy: EventLoopProxy<Ev>,
    window: Option<Arc<Window>>,
    gpu: Option<GpuWindow>,
    audio: Option<trx64_cli::audio::AudioOutput>,
    until: Instant,
    seconds: u64,
    list_modes: bool,
    toggle_after: Option<u64>,
    toggle_at: Option<Instant>,
}

/// Which modes each monitor offers, and which one exclusive fullscreen would take.
fn list_modes(el: &ActiveEventLoop) {
    for m in el.available_monitors() {
        let modes: Vec<trx64_cli::display::ModeInfo> = m
            .video_modes()
            .map(|v| trx64_cli::display::ModeInfo {
                width: v.size().width,
                height: v.size().height,
                refresh_mhz: v.refresh_rate_millihertz(),
                bit_depth: v.bit_depth(),
            })
            .collect();
        let cur = (m.size().width, m.size().height);
        let mut rates: Vec<u32> = modes.iter().filter(|x| (x.width, x.height) == cur).map(|x| x.refresh_mhz).collect();
        rates.sort_unstable();
        rates.dedup();
        println!(
            "{}: {}×{} @ {:?} mHz now; refresh rates at this size (mHz): {:?}",
            m.name().unwrap_or_default(),
            cur.0,
            cur.1,
            m.refresh_rate_millihertz(),
            rates
        );
        for (label, hz) in [("PAL", 985_248.0 / 19_656.0), ("NTSC", 1_022_730.0 / 17_095.0)] {
            match trx64_cli::display::pick_exclusive_mode(&modes, cur, hz) {
                Some(i) => println!(
                    "  {label}: exclusive → {}×{} @ {:.3} Hz",
                    modes[i].width,
                    modes[i].height,
                    modes[i].refresh_mhz as f64 / 1000.0
                ),
                None => println!("  {label}: no mode within 1% → borderless"),
            }
        }
    }
}

impl ApplicationHandler<Ev> for Probe {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.list_modes {
            list_modes(el);
            el.exit();
            return;
        }
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes().with_title("TRX64 pacing probe").with_inner_size(LogicalSize::new(768.0, 544.0));
        let window = Arc::new(el.create_window(attrs).expect("create window"));
        let proxy = self.proxy.clone();
        match GpuWindow::new(&self.engine, window.clone(), move || {
            let _ = proxy.send_event(Ev::FrameReady);
        }) {
            Ok(mut g) => {
                self.audio = trx64_cli::audio::AudioOutput::start(self.engine.shared_state().clone());
                g.set_audio_stats(self.audio.as_ref().map(|a| a.stats()));
                self.gpu = Some(g);
            }
            Err(e) => {
                eprintln!("GPU path unavailable: {e}");
                el.exit();
            }
        }
        self.window = Some(window);
        self.until = Instant::now() + Duration::from_secs(self.seconds);
        self.toggle_at = self.toggle_after.map(|t| Instant::now() + Duration::from_secs(t));
        el.set_control_flow(ControlFlow::WaitUntil(self.until));
    }

    fn user_event(&mut self, el: &ActiveEventLoop, _ev: Ev) {
        if self.toggle_at.is_some_and(|t| Instant::now() >= t) {
            self.toggle_at = None;
            self.engine.display().update(|s| s.fullscreen = !s.fullscreen);
        }
        if let Some(g) = &mut self.gpu {
            g.on_frame_ready();
        }
        if Instant::now() >= self.until {
            el.exit();
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(s) => {
                if let Some(g) = &mut self.gpu {
                    g.resize(s.width, s.height);
                }
            }
            WindowEvent::RedrawRequested => {
                if let Some(g) = &mut self.gpu {
                    g.redraw();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if Instant::now() >= self.until {
            el.exit();
        }
    }
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

/// wgpu reports why a swapchain call failed only through `log`; print warnings and up.
struct StderrLog;
impl log::Log for StderrLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Warn
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("[{} {}] {}", r.level(), r.target(), r.args());
        }
    }
    fn flush(&self) {}
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let _ = log::set_logger(&StderrLog).map(|()| log::set_max_level(log::LevelFilter::Warn));
    let rom_dir = arg(&args, "--rom-dir").map(PathBuf::from).unwrap_or_else(trx64_cli::default_rom_dir);
    let seconds: u64 = arg(&args, "--seconds").and_then(|s| s.parse().ok()).unwrap_or(10);
    let sync = arg(&args, "--sync").and_then(|s| PaceMode::parse(&s)).unwrap_or(PaceMode::Vrr);
    let backend = arg(&args, "--backend").and_then(|s| trx64_gpu::BackendPref::parse(&s)).unwrap_or(trx64_gpu::BackendPref::Auto);
    let model_name = arg(&args, "--model").unwrap_or_else(|| "c64-pal".into());
    let model = trx64_core::model::resolve(&model_name).unwrap_or_else(|e| panic!("{e}"));
    let fullscreen = arg(&args, "--fullscreen").and_then(|s| trx64_cli::display::FullscreenKind::parse(&s));
    let list_modes = args.iter().any(|a| a == "--list-modes");
    let toggle_after: Option<u64> = arg(&args, "--toggle-after").and_then(|s| s.parse().ok());
    let shader = arg(&args, "--shader");
    let shader_params: Vec<String> =
        args.windows(2).filter(|w| w[0] == "--shader-param").map(|w| w[1].clone()).collect();

    let engine = trx64_cli::boot_engine_with_model(&rom_dir, model).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    let _ = engine.exec_line("/run");
    engine.display().update(|s| {
        s.renderer = RendererKind::Gpu;
        s.sync = sync;
        s.backend = backend;
        if let Some(k) = fullscreen {
            s.fullscreen_kind = k;
            s.fullscreen = toggle_after.is_none();
        }
    });

    if let Some(p) = &shader {
        if let Err(e) = engine.shaders().apply_verb(&["load", p]) {
            eprintln!("{e}");
            std::process::exit(2);
        }
        for kv in &shader_params {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            if let Err(e) = engine.shaders().apply_verb(&["param", k, v]) {
                eprintln!("{e}");
            }
        }
    }

    let event_loop = EventLoop::<Ev>::with_user_event().build().expect("event loop");
    let mut probe = Probe {
        engine: engine.clone(),
        proxy: event_loop.create_proxy(),
        window: None,
        gpu: None,
        audio: None,
        until: Instant::now() + Duration::from_secs(seconds),
        seconds,
        list_modes,
        toggle_after,
        toggle_at: None,
    };
    let t0 = Instant::now();
    let c0 = trx64_daemon::machine_model(engine.shared_state()).timing;
    let clk0 = engine.snapshot().c64_cycles;
    event_loop.run_app(&mut probe).expect("run");
    if list_modes {
        return;
    }
    let secs = t0.elapsed().as_secs_f64();
    let clk1 = engine.snapshot().c64_cycles;

    println!("model:    {model_name} (target {:.4} Hz)", c0.frame_rate);
    println!("sync:     {}", sync.name());
    println!("{}", engine.display().status());
    if shader.is_some() {
        let params = engine.exec_line("/shader params").output;
        for line in params.lines().take(12) {
            println!("{line}");
        }
        if let Some(p) = arg(&args, "--shader-save") {
            println!("{}", engine.exec_line(&format!("/shader save {p}")).output);
        }
    }
    println!(
        "machine:  {} cycles in {secs:.2} s = {:.0} Hz (model clock {} Hz)",
        clk1.saturating_sub(clk0),
        clk1.saturating_sub(clk0) as f64 / secs,
        c0.cpu_hz
    );
    // Tear down in order: GPU path (stops the pacer) before the window.
    probe.gpu = None;
    probe.audio = None;
}
