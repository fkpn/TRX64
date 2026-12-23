//! Display settings shared between the cockpit (`/display` verb, CLI flags) and the
//! emulator window (fork, P1).
//!
//! The cockpit writes the wanted settings and bumps a generation; the window polls the
//! generation once per frame and applies what changed. The window writes back a status
//! block (adapter, present mode, measured rates) that `/display` prints. Nothing here
//! touches the machine.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use crate::pacer::PaceMode;

/// Which presentation path the window uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RendererKind {
    /// wgpu: D3D12 / Vulkan / Metal, exact-rate pacing, VRR.
    Gpu,
    /// The original softbuffer CPU blit on a ~20 ms timer.
    Soft,
}

impl RendererKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "gpu" => Some(RendererKind::Gpu),
            "soft" | "cpu" | "software" => Some(RendererKind::Soft),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            RendererKind::Gpu => "gpu",
            RendererKind::Soft => "soft",
        }
    }
}

/// What fullscreen means for this window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullscreenKind {
    /// A borderless window over the whole monitor, at the desktop's mode. The right
    /// choice with VRR: the display follows the C64 whatever the desktop's refresh.
    Borderless,
    /// Switch the monitor to a video mode at the C64's rate (50 Hz PAL, 59.94/60 Hz
    /// NTSC). For displays WITHOUT VRR: with `/display sync vsync` the display then is
    /// the emulation's clock, so every frame is shown exactly once without tearing.
    Exclusive,
}

impl FullscreenKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "borderless" | "windowed" => Some(FullscreenKind::Borderless),
            "exclusive" => Some(FullscreenKind::Exclusive),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            FullscreenKind::Borderless => "borderless",
            FullscreenKind::Exclusive => "exclusive",
        }
    }
}

/// A video mode a monitor offers (from winit's `video_modes`, flattened for testing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeInfo {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub bit_depth: u16,
}

/// The exclusive-fullscreen mode for a machine running at `target_hz`: the monitor's
/// mode whose refresh is within 1% of it (PAL 50.12 → 50 Hz; NTSC 59.83 → 59.94 or
/// 60 Hz). Among those: the monitor's current resolution first (no rescaling by the
/// display), then the closest refresh, the deepest colour, the largest size. `None`
/// when the monitor has no such mode.
pub fn pick_exclusive_mode(modes: &[ModeInfo], current: (u32, u32), target_hz: f64) -> Option<usize> {
    let off = |m: &ModeInfo| ((m.refresh_mhz as f64 / 1000.0 - target_hz) / target_hz).abs();
    modes
        .iter()
        .enumerate()
        .filter(|(_, m)| m.refresh_mhz > 0 && off(m) <= 0.01)
        .min_by(|(_, a), (_, b)| {
            let native = |m: &ModeInfo| (m.width, m.height) != current; // false sorts first
            native(a)
                .cmp(&native(b))
                .then(off(a).total_cmp(&off(b)))
                .then(b.bit_depth.cmp(&a.bit_depth))
                .then((b.width as u64 * b.height as u64).cmp(&(a.width as u64 * a.height as u64)))
        })
        .map(|(i, _)| i)
}

/// Everything the user can choose about the picture and its timing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplaySettings {
    pub renderer: RendererKind,
    pub backend: trx64_gpu::BackendPref,
    pub sync: PaceMode,
    pub scale: trx64_gpu::Scale,
    pub filter: trx64_gpu::Filter,
    /// Use the C64's true pixel aspect (PAL 0.9365, NTSC 0.75) instead of square pixels.
    pub true_aspect: bool,
    /// What Alt+Enter and `/display fullscreen on` switch to.
    pub fullscreen_kind: FullscreenKind,
    /// The window should be fullscreen (the window follows this; Alt+Enter flips it).
    pub fullscreen: bool,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        DisplaySettings {
            renderer: RendererKind::Gpu,
            backend: trx64_gpu::BackendPref::Auto,
            sync: PaceMode::Vrr,
            scale: trx64_gpu::Scale::Fit,
            filter: trx64_gpu::Filter::SharpBilinear,
            true_aspect: false,
            fullscreen_kind: FullscreenKind::Borderless,
            fullscreen: false,
        }
    }
}

/// The shared slot (lives in the `Engine`, so every surface reaches it).
#[derive(Default)]
pub struct DisplayShared {
    settings: Mutex<DisplaySettings>,
    generation: AtomicU64,
    status: Mutex<String>,
}

impl DisplayShared {
    pub fn new(settings: DisplaySettings) -> Self {
        DisplayShared { settings: Mutex::new(settings), generation: AtomicU64::new(0), status: Mutex::new(String::new()) }
    }
    pub fn get(&self) -> DisplaySettings {
        *self.settings.lock().unwrap()
    }
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
    /// Change the settings; the window picks it up on its next frame.
    pub fn update(&self, f: impl FnOnce(&mut DisplaySettings)) -> DisplaySettings {
        let mut s = self.settings.lock().unwrap();
        f(&mut s);
        self.generation.fetch_add(1, Ordering::SeqCst);
        *s
    }
    pub fn set_status(&self, text: String) {
        *self.status.lock().unwrap() = text;
    }
    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }
}

/// Parse the `/display` verb's arguments and apply them. Returns the reply text, or
/// `None` when the arguments ask only for the status.
pub fn apply_verb(shared: &DisplayShared, args: &[&str]) -> Result<Option<String>, String> {
    let [key, value, ..] = args else {
        return match args.first() {
            None | Some(&"status") => Ok(None),
            Some(k) => Err(format!("display: `{k}` needs a value — see `/display help`")),
        };
    };
    let msg = match key.to_ascii_lowercase().as_str() {
        "sync" => {
            let m = PaceMode::parse(value).ok_or("display sync: vrr | vsync | timer")?;
            shared.update(|s| s.sync = m);
            format!("sync → {}", m.name())
        }
        "scale" => {
            let v = match value.to_ascii_lowercase().as_str() {
                "integer" | "int" => trx64_gpu::Scale::Integer,
                "fit" => trx64_gpu::Scale::Fit,
                _ => return Err("display scale: integer | fit".into()),
            };
            shared.update(|s| s.scale = v);
            format!("scale → {value}")
        }
        "filter" => {
            let v = match value.to_ascii_lowercase().as_str() {
                "nearest" => trx64_gpu::Filter::Nearest,
                "sharp" | "sharp-bilinear" => trx64_gpu::Filter::SharpBilinear,
                _ => return Err("display filter: nearest | sharp".into()),
            };
            shared.update(|s| s.filter = v);
            format!("filter → {value}")
        }
        "aspect" | "par" => {
            let v = match value.to_ascii_lowercase().as_str() {
                "true" | "on" | "crt" | "4:3" => true,
                "square" | "off" => false,
                _ => return Err("display aspect: true | square".into()),
            };
            shared.update(|s| s.true_aspect = v);
            format!("aspect → {}", if v { "true (4:3 CRT)" } else { "square pixels" })
        }
        "fullscreen" | "fs" => {
            let v = value.to_ascii_lowercase();
            match v.as_str() {
                "off" | "window" => {
                    shared.update(|s| s.fullscreen = false);
                    "fullscreen → off".to_string()
                }
                "on" => {
                    let s = shared.update(|s| s.fullscreen = true);
                    format!("fullscreen → on ({})", s.fullscreen_kind.name())
                }
                _ => {
                    let k = FullscreenKind::parse(&v).ok_or("display fullscreen: borderless | exclusive | on | off")?;
                    shared.update(|s| {
                        s.fullscreen_kind = k;
                        s.fullscreen = true;
                    });
                    format!("fullscreen → {}", k.name())
                }
            }
        }
        other => return Err(format!("display: unknown setting `{other}` — see `/display help`")),
    };
    Ok(Some(msg))
}

pub const HELP: &str = "\
/display                       renderer, GPU, present mode, measured rates
/display sync vrr|vsync|timer  vrr: present every emulated frame immediately (G-Sync/FreeSync
                               follows the C64's 50.12/59.83 Hz) · vsync: the display's refresh
                               drives emulation · timer: exact-rate timer, mailbox present
/display scale integer|fit     whole-number scaling or largest fit
/display filter nearest|sharp  nearest neighbour or sharp-bilinear
/display aspect true|square    C64 pixel aspect on a 4:3 CRT, or square pixels
/display fullscreen borderless|exclusive|on|off
                               borderless: desktop mode (use with VRR) · exclusive: switch the
                               monitor to 50 Hz (PAL) / 59.94-60 Hz (NTSC) — for displays without
                               VRR, together with `sync vsync`; on Windows it renders through
                               Vulkan (with --gpu-backend auto). Alt+Enter toggles.
(renderer and graphics API are chosen at launch: --renderer gpu|soft, --gpu-backend)";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbs_change_settings_and_bump_the_generation() {
        let d = DisplayShared::new(DisplaySettings::default());
        let g0 = d.generation();
        assert!(apply_verb(&d, &["sync", "vsync"]).unwrap().is_some());
        assert_eq!(d.get().sync, PaceMode::Vsync);
        assert!(d.generation() > g0);
        apply_verb(&d, &["scale", "integer"]).unwrap();
        apply_verb(&d, &["filter", "nearest"]).unwrap();
        apply_verb(&d, &["aspect", "true"]).unwrap();
        let s = d.get();
        assert_eq!(s.scale, trx64_gpu::Scale::Integer);
        assert_eq!(s.filter, trx64_gpu::Filter::Nearest);
        assert!(s.true_aspect);
    }

    fn mode(width: u32, height: u32, hz: f64, bit_depth: u16) -> ModeInfo {
        ModeInfo { width, height, refresh_mhz: (hz * 1000.0).round() as u32, bit_depth }
    }

    #[test]
    fn exclusive_picks_50_hz_for_pal_at_the_native_resolution() {
        let modes = [
            mode(2560, 1440, 144.0, 32),
            mode(2560, 1440, 60.0, 32),
            mode(2560, 1440, 50.0, 32),
            mode(1920, 1080, 50.0, 32),
            mode(3840, 2160, 50.0, 32), // bigger, but not the monitor's current size
        ];
        let i = pick_exclusive_mode(&modes, (2560, 1440), 50.1245).unwrap();
        assert_eq!(modes[i], mode(2560, 1440, 50.0, 32));
    }

    #[test]
    fn exclusive_picks_59_94_over_60_for_ntsc() {
        let modes = [mode(1920, 1080, 60.0, 32), mode(1920, 1080, 59.94, 32), mode(1920, 1080, 50.0, 32)];
        let i = pick_exclusive_mode(&modes, (1920, 1080), 59.826).unwrap();
        assert_eq!(modes[i].refresh_mhz, 59_940);
        // Without 59.94, 60 Hz (0.29% off) is fine.
        let i = pick_exclusive_mode(&modes[..1], (1920, 1080), 59.826).unwrap();
        assert_eq!(modes[i].refresh_mhz, 60_000);
    }

    #[test]
    fn exclusive_prefers_another_resolution_at_the_right_rate_over_none() {
        let modes = [mode(2560, 1440, 144.0, 32), mode(1920, 1080, 50.0, 32)];
        let i = pick_exclusive_mode(&modes, (2560, 1440), 50.1245).unwrap();
        assert_eq!(modes[i], mode(1920, 1080, 50.0, 32));
    }

    #[test]
    fn exclusive_has_no_answer_without_a_matching_rate() {
        let modes = [mode(2560, 1440, 144.0, 32), mode(2560, 1440, 120.0, 32), mode(2560, 1440, 60.0, 32)];
        assert_eq!(pick_exclusive_mode(&modes, (2560, 1440), 50.1245), None, "60 Hz is 20% off PAL");
        assert_eq!(pick_exclusive_mode(&[], (2560, 1440), 50.1245), None);
    }

    #[test]
    fn fullscreen_verbs() {
        let d = DisplayShared::new(DisplaySettings::default());
        apply_verb(&d, &["fullscreen", "exclusive"]).unwrap();
        assert_eq!((d.get().fullscreen_kind, d.get().fullscreen), (FullscreenKind::Exclusive, true));
        apply_verb(&d, &["fullscreen", "off"]).unwrap();
        assert!(!d.get().fullscreen);
        apply_verb(&d, &["fullscreen", "on"]).unwrap();
        assert_eq!((d.get().fullscreen_kind, d.get().fullscreen), (FullscreenKind::Exclusive, true));
        assert!(apply_verb(&d, &["fullscreen", "maybe"]).is_err());
    }

    #[test]
    fn bare_and_status_ask_for_the_status_and_bad_input_says_why() {
        let d = DisplayShared::new(DisplaySettings::default());
        assert_eq!(apply_verb(&d, &[]).unwrap(), None);
        assert_eq!(apply_verb(&d, &["status"]).unwrap(), None);
        assert!(apply_verb(&d, &["sync", "sometimes"]).is_err());
        assert!(apply_verb(&d, &["colour", "red"]).is_err());
        assert!(apply_verb(&d, &["sync"]).is_err());
    }
}
