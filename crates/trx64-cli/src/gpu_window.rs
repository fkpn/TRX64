//! The GPU side of the emulator window (fork, P1): one `trx64_gpu::Renderer` on the
//! window's surface plus the [`Pacer`] thread that advances the machine frame by frame.
//!
//! `window.rs` owns the winit window and its events; it hands this module the window,
//! forwards `FrameReady` / resize / redraw, and falls back to its softbuffer path when
//! [`GpuWindow::new`] fails (no adapter, no surface). Kept out of `window.rs` so the
//! upstream file changes by a few hooks only.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::window::{Fullscreen, Window};

use crate::audio::AudioStats;
use crate::display::{pick_exclusive_mode, DisplaySettings, FullscreenKind, ModeInfo, RendererKind};
use crate::engine::Engine;
use crate::pacer::{Frame, PaceMode, Pacer};

pub struct GpuWindow {
    engine: Engine,
    window: Arc<Window>,
    /// `None` only for the moment a backend change replaces it (the old swapchain must be
    /// gone before the new one is made on the same window).
    renderer: Option<trx64_gpu::Renderer>,
    /// The backend the renderer was made for (see [`wanted_backend`]).
    backend: trx64_gpu::BackendPref,
    pacer: Pacer,
    frame: Frame,
    settings: DisplaySettings,
    generation: u64,
    ntsc: bool,
    last_status: Instant,
    presents: u64,
    skipped: u64,
    audio: Option<Arc<AudioStats>>,
    /// What the last fullscreen change did (e.g. the exclusive mode chosen).
    fullscreen_note: String,
    /// `/shader` generation last applied (`u64::MAX` = apply on the next frame).
    shader_gen: u64,
    /// The preset last asked of the renderer.
    shader_path: Option<PathBuf>,
    /// The `/shader load` count that `shader_path` came from (a repeat load recompiles).
    shader_load_seq: u64,
    /// The preset the renderer last reported active (parameters are applied when it changes).
    shader_active_seen: Option<PathBuf>,
    /// What was last reported to `/shader`.
    shader_reported: Option<trx64_gpu::ShaderStatus>,
}

impl GpuWindow {
    /// Bring up the GPU path for `window`. `notify` wakes the window's event loop when
    /// the pacer has a new picture (send `UserEvent::FrameReady` through the proxy).
    pub fn new(engine: &Engine, window: Arc<Window>, notify: impl Fn() + Send + 'static) -> Result<Self, String> {
        let settings = engine.display().get();
        if settings.renderer != RendererKind::Gpu {
            return Err("renderer: soft".into());
        }
        // Enter fullscreen before the swapchain exists, so it is created once at the final
        // size and mode instead of being rebuilt in the middle of a display-mode switch.
        let mut fullscreen_note =
            if settings.fullscreen { apply_fullscreen(&window, &settings, model_hz(engine)) } else { String::new() };
        let ntsc = is_ntsc(engine);
        let mut backend = wanted_backend(&settings);
        let renderer = match build_renderer(&window, &settings, ntsc, backend) {
            Ok(r) => r,
            Err(e) if settings.fullscreen && settings.fullscreen_kind == FullscreenKind::Exclusive => {
                // No swapchain in the exclusive mode (no Vulkan, or DX12 asked for by name):
                // go borderless, which every backend handles, on the backend asked for.
                let borderless = DisplaySettings { fullscreen_kind: FullscreenKind::Borderless, ..settings };
                apply_fullscreen(&window, &borderless, model_hz(engine));
                fullscreen_note = format!("borderless — exclusive fullscreen failed on {backend:?} ({e})");
                backend = settings.backend;
                build_renderer(&window, &settings, ntsc, backend)?
            }
            Err(e) => return Err(e),
        };
        // The pacer starts last: from here on it, not the wall-clock pump, runs the machine.
        let pacer = Pacer::start(engine.clone(), settings.sync, notify);
        let mut g = GpuWindow {
            engine: engine.clone(),
            window,
            renderer: Some(renderer),
            backend,
            pacer,
            frame: Frame::default(),
            settings,
            generation: engine.display().generation(),
            ntsc,
            last_status: Instant::now() - Duration::from_secs(1),
            presents: 0,
            skipped: 0,
            audio: None,
            fullscreen_note,
            shader_gen: u64::MAX,
            shader_path: None,
            shader_load_seq: 0,
            shader_active_seen: None,
            shader_reported: None,
        };
        g.follow_shader();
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
                // A model switch: PAL ↔ NTSC have different true pixel aspects — and, in
                // exclusive fullscreen, want a different display mode (50 vs 59.94/60 Hz).
                self.ntsc = ntsc;
                if let Some(r) = self.renderer.as_mut() {
                    r.set_look(look(&self.settings, ntsc));
                }
                if self.settings.fullscreen && self.settings.fullscreen_kind == FullscreenKind::Exclusive {
                    self.fullscreen_note = apply_fullscreen(&self.window, &self.settings, model_hz(&self.engine));
                }
            }
            if let Some(r) = self.renderer.as_mut() {
                r.upload_indices(&f.indices, f.width, f.height);
            }
            self.present(true);
        }
        if self.last_status.elapsed() >= Duration::from_millis(500) {
            self.publish_status();
        }
    }

    /// Present the last picture again (resize, expose).
    pub fn redraw(&mut self) {
        self.present(false);
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if let Some(r) = self.renderer.as_mut() {
            r.resize(width, height);
        }
    }

    /// Present the uploaded picture. Only the pacer's own frame (`for_pacer`) answers the
    /// pacer: a redraw (resize, expose) repeats a picture already shown, and counting it
    /// would let `Vsync` emulate the next frame early.
    fn present(&mut self, for_pacer: bool) {
        match self.renderer.as_mut().map(|r| r.render()) {
            Some(Ok(p)) => {
                self.presents += 1;
                if for_pacer {
                    self.pacer.presented(p.at);
                }
            }
            _ => {
                self.skipped += 1;
                if for_pacer {
                    self.pacer.present_failed();
                }
            }
        }
    }

    /// Apply `/display` changes made since the last look (called per frame, and by the
    /// window's idle tick so changes land while the machine is paused too).
    pub fn follow_settings(&mut self) {
        self.follow_shader();
        let generation = self.engine.display().generation();
        if generation == self.generation {
            return;
        }
        self.generation = generation;
        let s = self.engine.display().get();
        if s.sync != self.settings.sync {
            if let Some(r) = self.renderer.as_mut() {
                r.set_sync(gpu_sync(s.sync));
            }
            self.pacer.set_mode(s.sync);
        }
        if (s.fullscreen, s.fullscreen_kind) != (self.settings.fullscreen, self.settings.fullscreen_kind) {
            // Entering exclusive may need a backend change first (DX12 cannot make a
            // swapchain once the display mode has changed); leaving it, afterwards.
            let to_vulkan = wanted_backend(&s) != self.backend && wanted_backend(&s) == trx64_gpu::BackendPref::Vulkan;
            let mut problem = if to_vulkan { self.switch_backend(&s) } else { None };
            let note = apply_fullscreen(&self.window, &s, model_hz(&self.engine));
            if !to_vulkan {
                problem = self.switch_backend(&s);
            }
            self.fullscreen_note = match problem {
                Some(p) if note.is_empty() => p,
                Some(p) => format!("{note}; {p}"),
                None => note,
            };
        }
        self.settings = s;
        if let Some(r) = self.renderer.as_mut() {
            r.set_look(look(&s, self.ntsc));
        }
        self.publish_status();
    }

    /// Make the renderer use [`wanted_backend`]`(s)`, rebuilding it if needed. The old
    /// one is dropped first: two swapchains on one window conflict. Returns a note when
    /// it could not do what was wanted.
    fn switch_backend(&mut self, s: &DisplaySettings) -> Option<String> {
        let want = wanted_backend(s);
        if want == self.backend && self.renderer.is_some() {
            return None;
        }
        self.renderer = None;
        let (built, mut problem) = match build_renderer(&self.window, s, self.ntsc, want) {
            Ok(r) => {
                self.backend = want;
                (Ok(r), None)
            }
            Err(e) => (
                build_renderer(&self.window, s, self.ntsc, self.backend),
                Some(format!("{want:?} unavailable, staying on {:?}: {e}", self.backend)),
            ),
        };
        match built {
            Ok(mut r) => {
                if self.frame.width > 0 {
                    r.upload_indices(&self.frame.indices, self.frame.width, self.frame.height);
                }
                self.renderer = Some(r);
                // A new renderer has no shader: load the wanted one again.
                self.shader_gen = u64::MAX;
                self.shader_path = None;
                self.shader_active_seen = None;
            }
            Err(e) => problem = Some(format!("GPU renderer lost: {e}")),
        }
        problem
    }

    /// Bring the renderer's shader to what `/shader` asks for, and report back.
    fn follow_shader(&mut self) {
        let Some(r) = self.renderer.as_mut() else { return };
        let shared = self.engine.shaders();
        let mut load_error = None;
        let generation = shared.generation();
        if generation != self.shader_gen {
            self.shader_gen = generation;
            let w = shared.wanted();
            if w.path != self.shader_path || w.load_seq != self.shader_load_seq {
                match &w.path {
                    Some(p) => {
                        if let Err(e) = r.load_shader(p, w.params.clone().into_iter().collect()) {
                            load_error = Some(e);
                        }
                    }
                    None => r.clear_shader(),
                }
                self.shader_path = w.path.clone();
                self.shader_load_seq = w.load_seq;
                self.shader_active_seen = None;
            } else {
                apply_shader_params(r, &w);
            }
            self.shader_reported = None;
        }
        let mut status = r.shader_status();
        let active = status.active.as_ref().map(|a| a.0.clone());
        if active != self.shader_active_seen {
            self.shader_active_seen = active;
            apply_shader_params(r, &shared.wanted());
            self.shader_reported = None;
        }
        if load_error.is_some() {
            status.error = load_error;
        }
        if self.shader_reported.as_ref() != Some(&status) {
            shared.set_report(crate::shader_cmd::ShaderReport {
                window: true,
                status: status.clone(),
                params: r.shader_params(),
            });
            self.shader_reported = Some(status);
        }
    }

    fn publish_status(&mut self) {
        self.last_status = Instant::now();
        // The monitor can change (the window was dragged); vsync mode needs its rate.
        let mhz = self.window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).unwrap_or(0);
        self.pacer.set_display_mhz(mhz);
        let Some(renderer) = self.renderer.as_ref() else {
            self.engine.display().set_status(format!("  gpu:      no renderer — {}", self.fullscreen_note));
            return;
        };
        let info = renderer.info();
        let supports_vrr = renderer.supports(trx64_gpu::Sync::Vrr);
        let (emu, pres) = self.pacer.stats();
        let rate = |s: Option<(f64, f64, usize)>| match s {
            Some((mean, sd, n)) if mean > 0.0 => {
                format!("{mean:.3} ms ±{sd:.3} ({:.3} Hz, {n} samples)", 1000.0 / mean)
            }
            _ => "—".to_string(),
        };
        let t = trx64_daemon::machine_model(self.engine.shared_state()).timing;
        let vrr_note = if self.settings.sync == PaceMode::Vrr && !supports_vrr {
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
        let fullscreen = if self.window.fullscreen().is_none() {
            "off".to_string()
        } else if self.fullscreen_note.is_empty() {
            self.settings.fullscreen_kind.name().to_string()
        } else {
            self.fullscreen_note.clone()
        };
        let exclusive_vrr_note = if matches!(self.window.fullscreen(), Some(Fullscreen::Exclusive(_)))
            && self.settings.sync != PaceMode::Vsync
        {
            "\n  TIP:      exclusive fullscreen is for displays without VRR; `/display sync vsync` makes the display the clock"
        } else {
            ""
        };
        let gpu_note = match &info.last_error {
            Some(e) => format!("\n  NOTE:     last GPU error (recovered): {e}"),
            None => String::new(),
        };
        let v = info.viewport;
        let shader = self.engine.shaders().summary();
        self.engine.display().set_status(format!(
            "  gpu:      {} ({})\n  shader:   {shader}\n  present:  {} (offered: {}), display {display}, fullscreen {fullscreen}\n  surface:  {}×{}, picture {}×{} at ({},{})\n  target:   {:.4} Hz ({:.4} ms)\n  emulated: {}\n  shown:    {}\n  frames:   {} presented, {} skipped, {} never shown\n  audio:    {audio}{vrr_note}{vsync_note}{exclusive_vrr_note}{gpu_note}",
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
        self.engine.shaders().set_report(crate::shader_cmd::ShaderReport::default());
    }
}

/// Make `window`'s fullscreen state match `s`. Exclusive fullscreen switches the monitor
/// to the mode nearest the C64's rate (see [`pick_exclusive_mode`]); without one it falls
/// back to borderless. Returns a note for `/display` (empty when there is nothing to say).
pub fn apply_fullscreen(window: &Window, s: &DisplaySettings, target_hz: f64) -> String {
    if !s.fullscreen {
        window.set_fullscreen(None);
        return String::new();
    }
    if s.fullscreen_kind == FullscreenKind::Borderless {
        window.set_fullscreen(Some(Fullscreen::Borderless(None)));
        return String::new();
    }
    let Some(monitor) = window.current_monitor() else {
        window.set_fullscreen(Some(Fullscreen::Borderless(None)));
        return "borderless (the monitor's modes are unknown)".to_string();
    };
    let handles: Vec<_> = monitor.video_modes().collect();
    let infos: Vec<ModeInfo> = handles
        .iter()
        .map(|m| ModeInfo {
            width: m.size().width,
            height: m.size().height,
            refresh_mhz: m.refresh_rate_millihertz(),
            bit_depth: m.bit_depth(),
        })
        .collect();
    let current = (monitor.size().width, monitor.size().height);
    match pick_exclusive_mode(&infos, current, target_hz) {
        Some(i) => {
            let m = infos[i];
            window.set_fullscreen(Some(Fullscreen::Exclusive(handles[i].clone())));
            format!("exclusive {}×{} @ {:.3} Hz", m.width, m.height, m.refresh_mhz as f64 / 1000.0)
        }
        None => {
            window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            format!("borderless — this monitor offers no mode within 1% of {target_hz:.3} Hz")
        }
    }
}

/// Every parameter of the active preset at the user's value, or the preset's own.
fn apply_shader_params(r: &mut trx64_gpu::Renderer, w: &crate::shader_cmd::ShaderWanted) {
    for p in r.shader_params() {
        let want = w.params.get(&p.id).copied().unwrap_or(p.initial);
        if want != p.value {
            let _ = r.set_shader_param(&p.id, want);
        }
    }
}

/// The running model's exact frame rate.
pub fn model_hz(engine: &Engine) -> f64 {
    trx64_daemon::machine_model(engine.shared_state()).timing.frame_rate
}

/// The backend to use for `s`. In `auto` on Windows, exclusive fullscreen runs on
/// Vulkan: once winit has switched the display mode, DXGI refuses to create a swapchain
/// for the window (`DXGI_ERROR_INVALID_CALL`), and wgpu re-creates it on every resize.
fn wanted_backend(s: &DisplaySettings) -> trx64_gpu::BackendPref {
    let exclusive = s.fullscreen && s.fullscreen_kind == FullscreenKind::Exclusive;
    if cfg!(windows) && exclusive && s.backend == trx64_gpu::BackendPref::Auto {
        trx64_gpu::BackendPref::Vulkan
    } else {
        s.backend
    }
}

fn build_renderer(
    window: &Arc<Window>,
    s: &DisplaySettings,
    ntsc: bool,
    backend: trx64_gpu::BackendPref,
) -> Result<trx64_gpu::Renderer, String> {
    let size = window.inner_size();
    let mut r = trx64_gpu::Renderer::new(window.clone(), size.width, size.height, backend, gpu_sync(s.sync), look(s, ntsc))?;
    r.set_palette(&trx64_core::render::COLODORE);
    Ok(r)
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
