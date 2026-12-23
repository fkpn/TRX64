//! RetroArch `.slangp` shader presets through librashader (fork, P3).
//!
//! The chain's input is the palette pass's RGBA texture at the C64's native canvas size
//! (borders included), its output a texture exactly the size of the picture on screen, so
//! `OutputSize` and every viewport-scaled pass see the real picture size. The renderer
//! then copies that texture into the letterbox 1:1.
//!
//! Presets compile on a worker thread (a large preset such as crt-royale takes seconds),
//! and the finished chain is swapped in at the next frame; until then the picture keeps
//! its previous look.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};

use librashader::presets::{get_parameter_meta, ShaderFeatures, ShaderPreset};
use librashader::runtime::wgpu::{FilterChain, FilterChainOptions, FrameOptions};
use librashader::runtime::{FilterChainParameters, Size, Viewport};

use crate::{ShaderParam, ShaderStatus};

pub(crate) struct Loaded {
    chain: FilterChain,
    path: PathBuf,
    passes: usize,
    /// Parameter metadata in the order the preset's passes declare them.
    meta: Vec<ShaderParam>,
}

/// The renderer's shader slot: the active chain, a load in flight, the last error.
#[derive(Default)]
pub(crate) struct ShaderSlot {
    active: Option<Loaded>,
    pending: Option<(PathBuf, Receiver<Result<Loaded, String>>)>,
    error: Option<String>,
}

impl ShaderSlot {
    /// Start compiling `path` on a worker thread. Parameter values in `overrides` are
    /// applied once it is loaded.
    pub(crate) fn load(
        &mut self,
        path: &Path,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        adapter: &wgpu::AdapterInfo,
        overrides: HashMap<String, f32>,
    ) {
        let (tx, rx) = channel();
        let (path_owned, device, queue, adapter) = (path.to_path_buf(), device.clone(), queue.clone(), adapter.clone());
        let spawned = std::thread::Builder::new().name("shader compile".into()).spawn(move || {
            // librashader can panic on presets it does not expect; that is a failed
            // load, not a reason to lose the window.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                compile(&path_owned, &device, &queue, adapter, &overrides)
            }))
            .unwrap_or_else(|p| Err(format!("shader compiler panicked: {}", panic_text(&p))));
            let _ = tx.send(result);
        });
        match spawned {
            Ok(_) => {
                self.pending = Some((path.to_path_buf(), rx));
                self.error = None;
            }
            Err(e) => self.error = Some(format!("no compile thread: {e}")),
        }
    }

    /// The chain failed while drawing: drop it and say why.
    pub(crate) fn fail(&mut self, e: String) {
        self.active = None;
        self.error = Some(e);
    }

    pub(crate) fn clear(&mut self) {
        self.active = None;
        self.pending = None;
        self.error = None;
    }

    /// Take a finished load, if one arrived. Returns true when the active chain changed.
    pub(crate) fn poll(&mut self) -> bool {
        let Some((_, rx)) = &self.pending else { return false };
        match rx.try_recv() {
            Ok(Ok(loaded)) => {
                self.active = Some(loaded);
                self.pending = None;
                self.error = None;
                true
            }
            Ok(Err(e)) => {
                self.pending = None;
                self.error = Some(e);
                false
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.pending = None;
                self.error = Some("the shader compile thread ended without a result".into());
                false
            }
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn status(&self) -> ShaderStatus {
        ShaderStatus {
            active: self.active.as_ref().map(|l| (l.path.clone(), l.passes)),
            loading: self.pending.as_ref().map(|(p, _)| p.clone()),
            error: self.error.clone(),
        }
    }

    /// The active preset's parameters with their current values.
    pub(crate) fn params(&self) -> Vec<ShaderParam> {
        let Some(l) = &self.active else { return Vec::new() };
        let values = l.chain.parameters();
        l.meta
            .iter()
            .map(|m| ShaderParam { value: values.parameter_value(&m.id).unwrap_or(m.value), ..m.clone() })
            .collect()
    }

    /// Set a parameter (clamped to its range). Returns the value now in effect.
    pub(crate) fn set_param(&mut self, id: &str, value: f32) -> Result<f32, String> {
        let l = self.active.as_mut().ok_or("no shader loaded")?;
        let m = l.meta.iter().find(|m| m.id.eq_ignore_ascii_case(id)).ok_or_else(|| format!("no parameter '{id}'"))?;
        let v = value.clamp(m.minimum.min(m.maximum), m.maximum.max(m.minimum));
        l.chain.parameters().set_parameter_value(&m.id, v);
        Ok(v)
    }

    /// Record the chain: `input` (native canvas) → `output` (the picture, `size`).
    pub(crate) fn frame(
        &mut self,
        input: &wgpu::Texture,
        output: &wgpu::TextureView,
        size: (u32, u32),
        format: wgpu::TextureFormat,
        enc: &mut wgpu::CommandEncoder,
        frame_count: usize,
    ) -> Result<(), String> {
        let l = self.active.as_mut().ok_or("no shader loaded")?;
        let size = Size { width: size.0, height: size.1 };
        let viewport = Viewport {
            x: 0.0,
            y: 0.0,
            mvp: None,
            output: librashader::runtime::wgpu::WgpuOutputView::new_from_raw(output, size, format),
            size,
        };
        let options = FrameOptions::default();
        l.chain.frame(input, &viewport, enc, frame_count, Some(&options)).map_err(|e| e.to_string())
    }
}

fn compile(
    path: &Path,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    adapter: wgpu::AdapterInfo,
    overrides: &HashMap<String, f32>,
) -> Result<Loaded, String> {
    let features = ShaderFeatures::ORIGINAL_ASPECT_UNIFORMS | ShaderFeatures::FRAMETIME_UNIFORMS;
    let preset = ShaderPreset::try_parse(path, features).map_err(|e| format!("{}: {}", path.display(), tidy(&e.to_string())))?;
    let passes = preset.passes.len();
    let order = declaration_order(&preset);
    let mut meta: Vec<ShaderParam> = get_parameter_meta(&preset)
        .map_err(|e| format!("{}: {}", path.display(), tidy(&e.to_string())))?
        .map(|p| ShaderParam {
            id: p.id.to_string(),
            description: p.description,
            value: p.initial,
            initial: p.initial,
            minimum: p.minimum,
            maximum: p.maximum,
            step: p.step,
        })
        .collect();
    meta.sort_by_key(|p| (order.get(&p.id).copied().unwrap_or(usize::MAX), p.id.clone()));

    // librashader's cache also makes a wgpu PipelineCache, which only some backends have
    // (Vulkan yes, DX12 no): without the feature every pipeline would come out invalid.
    let enable_cache = device.features().contains(wgpu::Features::PIPELINE_CACHE);
    let options = FilterChainOptions { force_no_mipmaps: false, enable_cache, adapter_info: Some(adapter) };
    let chain = FilterChain::load_from_preset(preset, device, queue, Some(&options))
        .map_err(|e| format!("{}: {}", path.display(), tidy(&e.to_string())))?;
    for (id, v) in overrides {
        if meta.iter().any(|m| &m.id == id) {
            chain.parameters().set_parameter_value(id, *v);
        }
    }
    Ok(Loaded { chain, path: path.to_path_buf(), passes, meta })
}

/// Where each parameter is first declared (`#pragma parameter NAME …` in pass order), so
/// `/shader params` lists them as the preset's author grouped them. Parameters declared
/// only in included files sort after these, by name.
fn declaration_order(preset: &ShaderPreset) -> HashMap<String, usize> {
    let mut order = HashMap::new();
    for pass in &preset.passes {
        let Ok(text) = std::fs::read_to_string(&pass.path) else { continue };
        for line in text.lines() {
            let mut words = line.split_whitespace();
            if words.next() == Some("#pragma") && words.next() == Some("parameter") {
                if let Some(id) = words.next() {
                    let n = order.len();
                    order.entry(id.to_string()).or_insert(n);
                }
            }
        }
    }
    order
}

/// librashader quotes paths with Debug escaping (`"\\\\?\\C:\\x"`); show them as typed.
fn tidy(e: &str) -> String {
    e.replace(r"\\", r"\").replace(r"\\?\", "")
}

fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn error_paths_lose_their_debug_escaping() {
        let raw = r#"io error on file "\\\\?\\C:\\shaders\\x.slang": not found"#;
        assert_eq!(super::tidy(raw), r#"io error on file "C:\shaders\x.slang": not found"#);
    }
}
