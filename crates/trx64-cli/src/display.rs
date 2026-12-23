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
