//! The GPU side of the emulator window (fork, P1): one `trx64_gpu::Renderer` on the
//! window's surface plus the [`Pacer`] thread that advances the machine frame by frame.
//!
//! `window.rs` owns the winit window and its events; it hands this module the window,
//! forwards `FrameReady` / resize / redraw, and falls back to its softbuffer path when
//! [`GpuWindow::new`] fails (no adapter, no surface). Kept out of `window.rs` so the
//! upstream file changes by a few hooks only.

use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::window::Window;

use crate::audio::AudioStats;
use crate::display::{DisplaySettings, RendererKind};
use crate::engine::Engine;
use crate::pacer::{Frame, PaceMode, Pacer};

pub struct GpuWindow {
    engine: Engine,
    window: Arc<Window>,
    renderer: trx64_gpu::Renderer,
    pacer: Pacer,
    frame: Frame,
    settings: DisplaySettings,
    generation: u64,
    ntsc: bool,
    last_status: Instant,
    presents: u64,
    skipped: u64,
    audio: Option<Arc<AudioStats>>,
}

impl GpuWindow {
    /// Bring up the GPU path for `window`. `notify` wakes the window's event loop when
    /// the pacer has a new picture (send `UserEvent::FrameReady` through the proxy).
    pub fn new(engine: &Engine, window: Arc<Window>, notify: impl Fn() + Send + 'static) -> Result<Self, String> {
        let settings = engine.display().get();
        if settings.renderer != RendererKind::Gpu {
            return Err("renderer: soft".into());
        }
        let size = window.inner_size();
        let ntsc = is_ntsc(engine);
        let mut renderer = trx64_gpu::Renderer::new(
            window.clone(),
            size.width,
            size.height,
            settings.backend,
            gpu_sync(settings.sync),
            look(&settings, ntsc),
        )?;
        renderer.set_palette(&trx64_core::render::COLODORE);
        // The pacer starts last: from here on it, not the wall-clock pump, runs the machine.
        let pacer = Pacer::start(engine.clone(), settings.sync, notify);
        let mut g = GpuWindow {
            engine: engine.clone(),
            window,
            renderer,
            pacer,
            frame: Frame::default(),
            settings,
            generation: engine.display().generation(),
            ntsc,
            last_status: Instant::now() - Duration::from_secs(1),
            presents: 0,
            skipped: 0,
            audio: None,
        };
        g.publish_status();
        Ok(g)
    }

    /// The audio path's figures, shown in `/display`.
    pub fn set_audio_stats(&mut self, stats: Option<Arc<AudioStats>>) {
        self.audio = stats;
    }

    /// A new picture is waiting: upload and present it.
    pub fn on_frame_ready(&mut self) {
        self.follow_settings();
        if self.pacer.take_frame(&mut self.frame) {
            let f = &self.frame;
            let ntsc = f.height < 260;
            if ntsc != self.ntsc {
                // A model switch: PAL ↔ NTSC have different true pixel aspects.
                self.ntsc = ntsc;
                self.renderer.set_look(look(&self.settings, ntsc));
            }
            self.renderer.upload_indices(&f.indices, f.width, f.height);
            self.present();
        }
        if self.last_status.elapsed() >= Duration::from_millis(500) {
            self.publish_status();
        }
    }

    /// Present the last picture again (resize, expose).
    pub fn redraw(&mut self) {
        self.present();
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.renderer.resize(width, height);
    }

    fn present(&mut self) {
        match self.renderer.render() {
            Ok(p) => {
                self.presents += 1;
                self.pacer.presented(p.at);
            }
            Err(_) => self.skipped += 1,
        }
    }

    /// Apply `/display` changes made since the last frame.
    fn follow_settings(&mut self) {
        let generation = self.engine.display().generation();
        if generation == self.generation {
            return;
        }
        self.generation = generation;
        let s = self.engine.display().get();
        if s.sync != self.settings.sync {
            self.renderer.set_sync(gpu_sync(s.sync));
            self.pacer.set_mode(s.sync);
        }
        self.settings = s;
        self.renderer.set_look(look(&s, self.ntsc));
        self.publish_status();
    }

    fn publish_status(&mut self) {
        self.last_status = Instant::now();
        // The monitor can change (the window was dragged); vsync mode needs its rate.
        let mhz = self.window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).unwrap_or(0);
        self.pacer.set_display_mhz(mhz);
        let info = self.renderer.info();
        let (emu, pres) = self.pacer.stats();
        let rate = |s: Option<(f64, f64, usize)>| match s {
            Some((mean, sd, n)) if mean > 0.0 => {
                format!("{mean:.3} ms ±{sd:.3} ({:.3} Hz, {n} samples)", 1000.0 / mean)
            }
            _ => "—".to_string(),
        };
        let t = trx64_daemon::machine_model(self.engine.shared_state()).timing;
        let vrr_note = if self.settings.sync == PaceMode::Vrr && !self.renderer.supports(trx64_gpu::Sync::Vrr) {
            "\n  WARNING:  this surface cannot present with tearing allowed, so VRR cannot follow the C64 rate"
        } else {
            ""
        };
        let audio = match &self.audio {
            Some(a) => a.summary(),
            None => "muted (no output device)".to_string(),
        };
        let display = if mhz > 0 { format!("{:.3} Hz", mhz as f64 / 1000.0) } else { "unknown".to_string() };
        let vsync_note = if self.pacer.vsync_by_timer() {
            format!("\n  NOTE:     the display runs at {display}, too far from the C64's {:.3} Hz to drive emulation;\n            pacing by the exact timer, presenting on vblank (expect judder; use vrr, or a matching display mode)", t.frame_rate)
        } else {
            String::new()
        };
        let v = info.viewport;
        self.engine.display().set_status(format!(
            "  gpu:      {} ({})\n  present:  {} (offered: {}), display {display}\n  surface:  {}×{}, picture {}×{} at ({},{})\n  target:   {:.4} Hz ({:.4} ms)\n  emulated: {}\n  shown:    {}\n  frames:   {} presented, {} skipped, {} never shown\n  audio:    {audio}{vrr_note}{vsync_note}",
            info.adapter,
            info.backend,
            info.present_mode,
            info.present_modes.join(", "),
            info.surface.0,
            info.surface.1,
            v.w,
            v.h,
            v.x,
            v.y,
            t.frame_rate,
            1000.0 / t.frame_rate,
            rate(emu),
            rate(pres),
            self.presents,
            self.skipped,
            self.pacer.replaced(),
        ));
    }
}

impl Drop for GpuWindow {
    fn drop(&mut self) {
        // `pacer` drops with the struct and hands the machine back to the wall-clock pump.
        self.engine.display().set_status(String::new());
    }
}

fn gpu_sync(mode: PaceMode) -> trx64_gpu::Sync {
    match mode {
        PaceMode::Vrr => trx64_gpu::Sync::Vrr,
        PaceMode::Vsync => trx64_gpu::Sync::Vsync,
        PaceMode::Timer => trx64_gpu::Sync::Mailbox,
    }
}

fn look(s: &DisplaySettings, ntsc: bool) -> trx64_gpu::Look {
    trx64_gpu::Look {
        scale: s.scale,
        filter: s.filter,
        par: if s.true_aspect { trx64_gpu::c64_par(ntsc) } else { 1.0 },
    }
}

fn is_ntsc(engine: &Engine) -> bool {
    trx64_daemon::machine_model(engine.shared_state()).timing.lines_per_frame < 300
}
