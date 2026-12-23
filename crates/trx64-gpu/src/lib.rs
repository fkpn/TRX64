//! GPU presentation for the TRX64 emulator window (fork, P1).
//!
//! Takes the VIC's palette-index canvas (384×272 PAL, 384×247 NTSC) and a 16-colour
//! palette, expands it on the GPU into an RGBA "source" texture at native resolution,
//! and scales that into a letterboxed viewport on the window's swapchain.
//!
//! Presentation is the point of this crate, not the drawing: the caller decides WHEN a
//! frame is presented (once per emulated frame, see the CLI's pacer), and this crate
//! decides HOW, through the swapchain's present mode:
//!
//! - [`Sync::Vrr`] → `Immediate`. On D3D12, wgpu creates every swapchain with
//!   `DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING` and presents `Immediate` with sync interval 0 +
//!   `DXGI_PRESENT_ALLOW_TEARING` — exactly what G-Sync/FreeSync need in a window, so a
//!   frame presented every 19.95 ms drives the display at 50.12 Hz.
//! - [`Sync::Vsync`] → `Fifo`: `present` waits for the display (the emulator follows it).
//! - [`Sync::Mailbox`] → `Mailbox`: newest frame wins at the next refresh, no tearing.
//!
//! The swapchain keeps at most one frame queued (`desired_maximum_frame_latency = 1`).

pub mod viewport;
#[cfg(feature = "shaders")]
mod shader;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub use viewport::{c64_par, place, Rect, Scale};

/// How presented frames reach the display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sync {
    /// Present immediately (tearing allowed): the display follows the caller's cadence
    /// on a VRR (G-Sync/FreeSync) display.
    Vrr,
    /// Present on vblank; `render` blocks until the display takes the frame.
    Vsync,
    /// The newest frame is shown at the next vblank; never blocks, never tears.
    Mailbox,
}

impl Sync {
    pub fn name(self) -> &'static str {
        match self {
            Sync::Vrr => "vrr",
            Sync::Vsync => "vsync",
            Sync::Mailbox => "mailbox",
        }
    }
}

/// Texture filtering for the scale pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Nearest,
    /// Crisp pixels without uneven widths at non-integer scales.
    SharpBilinear,
}

/// Which graphics API to ask wgpu for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendPref {
    /// The platform's primary API: D3D12 on Windows, Metal on macOS, Vulkan elsewhere.
    Auto,
    Dx12,
    Vulkan,
    Metal,
    Gl,
}

impl BackendPref {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "auto" => BackendPref::Auto,
            "dx12" | "d3d12" => BackendPref::Dx12,
            "vulkan" | "vk" => BackendPref::Vulkan,
            "metal" | "mtl" => BackendPref::Metal,
            "gl" | "opengl" => BackendPref::Gl,
            _ => return None,
        })
    }

    fn backends(self) -> wgpu::Backends {
        match self {
            BackendPref::Auto => {
                if cfg!(windows) {
                    wgpu::Backends::DX12
                } else if cfg!(target_vendor = "apple") {
                    wgpu::Backends::METAL
                } else {
                    wgpu::Backends::VULKAN
                }
            }
            BackendPref::Dx12 => wgpu::Backends::DX12,
            BackendPref::Vulkan => wgpu::Backends::VULKAN,
            BackendPref::Metal => wgpu::Backends::METAL,
            BackendPref::Gl => wgpu::Backends::GL,
        }
    }
}

/// Everything the scale pass needs to know about how the picture should look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub scale: Scale,
    pub filter: Filter,
    /// Pixel aspect ratio (pixel width ÷ height). 1.0 = square pixels (TRX64's historical
    /// output); [`c64_par`] for a 4:3 CRT's true shape.
    pub par: f64,
}

impl Default for Look {
    fn default() -> Self {
        Look { scale: Scale::Fit, filter: Filter::SharpBilinear, par: 1.0 }
    }
}

/// What the renderer ended up with — for the cockpit's `/video`.
#[derive(Clone, Debug)]
pub struct Info {
    pub adapter: String,
    pub backend: String,
    pub sync: Sync,
    pub present_mode: String,
    /// Present modes the surface offers.
    pub present_modes: Vec<String>,
    pub surface: (u32, u32),
    pub viewport: Rect,
    /// The last GPU error that was caught instead of aborting (e.g. a swapchain resize
    /// refused during a display-mode switch), if any.
    pub last_error: Option<String>,
}

/// One `#pragma parameter` of the loaded shader preset.
#[derive(Clone, Debug, PartialEq)]
pub struct ShaderParam {
    pub id: String,
    pub description: String,
    pub value: f32,
    pub initial: f32,
    pub minimum: f32,
    pub maximum: f32,
    pub step: f32,
}

/// The shader slot, for status lines.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderStatus {
    /// The active preset and its pass count.
    pub active: Option<(PathBuf, usize)>,
    /// A preset being compiled.
    pub loading: Option<PathBuf>,
    /// Why the last load (or draw) failed.
    pub error: Option<String>,
}

/// Can this build load `.slangp` presets (the `shaders` feature)?
pub const SHADERS: bool = cfg!(feature = "shaders");

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ScaleParams {
    src_size: [f32; 2],
    out_size: [f32; 2],
    mode: u32,
    _pad: [u32; 3],
}

/// The GPU side of the emulator window. Create it on the thread that owns the window.
pub struct Renderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    caps: wgpu::SurfaceCapabilities,
    adapter_info: wgpu::AdapterInfo,
    sync: Sync,
    look: Look,

    // Pass 1: palette expansion.
    palette_pipeline: wgpu::RenderPipeline,
    palette_layout: wgpu::BindGroupLayout,
    palette_buf: wgpu::Buffer,
    index_tex: wgpu::Texture,
    source_tex: wgpu::Texture,
    palette_bind: wgpu::BindGroup,

    // Pass 2: scale to the window.
    scale_pipeline: wgpu::RenderPipeline,
    scale_layout: wgpu::BindGroupLayout,
    scale_buf: wgpu::Buffer,
    scale_bind: wgpu::BindGroup,
    samp_nearest: wgpu::Sampler,
    samp_linear: wgpu::Sampler,

    src_size: (u32, u32),
    viewport: Rect,
    /// A frame has been uploaded since creation (until then, render clears to black).
    has_frame: bool,
    /// The last `configure` failed (DXGI refuses `ResizeBuffers` while the window is
    /// mid display-mode switch); retry before the next frame.
    needs_configure: bool,
    /// Errors nothing else captured. wgpu's default handler panics; a display hiccup
    /// must not take the emulator down, so they are recorded here instead.
    last_error: Arc<Mutex<Option<String>>>,

    /// Pictures uploaded (a shader's `FrameCount`).
    frame_count: usize,
    /// Scale params for copying a shader's output into the letterbox 1:1.
    #[cfg(feature = "shaders")]
    copy_buf: wgpu::Buffer,
    #[cfg(feature = "shaders")]
    shader: shader::ShaderSlot,
    /// The shader chain's output, picture-sized, and its bind group for the copy.
    #[cfg(feature = "shaders")]
    shader_out: Option<(wgpu::Texture, wgpu::BindGroup, (u32, u32))>,
}

/// Why a frame was not presented.
#[derive(Debug)]
pub enum RenderError {
    /// The surface is gone or zero-sized (minimised): skip, try again later.
    Skipped,
    /// The surface had to be reconfigured; the frame was dropped.
    Reconfigured,
    Fatal(String),
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenderError::Skipped => write!(f, "skipped"),
            RenderError::Reconfigured => write!(f, "surface reconfigured"),
            RenderError::Fatal(e) => write!(f, "{e}"),
        }
    }
}

/// Configure the surface inside a validation scope, so a refusal comes back as a value
/// instead of reaching the uncaptured-error handler.
fn try_configure(surface: &wgpu::Surface<'_>, device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) -> Option<String> {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    surface.configure(device, config);
    pollster::block_on(scope.pop()).map(|e| one_line(&e))
}

/// wgpu errors print over several lines ("Validation Error / Caused by: / …"); fold them
/// into one for a status line.
fn one_line(e: &wgpu::Error) -> String {
    e.to_string().lines().map(str::trim).filter(|l| !l.is_empty() && *l != "Caused by:").collect::<Vec<_>>().join(": ")
}

impl Renderer {
    /// Create the device and swapchain for `window` (any raw-window-handle 0.6 window,
    /// e.g. `Arc<winit::window::Window>`), sized `width×height` physical pixels.
    pub fn new<W>(window: W, width: u32, height: u32, backend: BackendPref, sync: Sync, look: Look) -> Result<Self, String>
    where
        W: wgpu::WindowHandle + wgpu::rwh::HasDisplayHandle + 'static,
    {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: backend.backends(),
            ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
        });
        let surface = instance.create_surface(window).map_err(|e| format!("create surface: {e}"))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("no {backend:?} adapter for this window: {e}"))?;
        let adapter_info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("trx64-gpu"),
            required_features: wanted_features(&adapter),
            required_limits: wanted_limits(&adapter),
            ..Default::default()
        }))
        .map_err(|e| format!("request device: {e}"))?;
        let last_error: Arc<Mutex<Option<String>>> = Arc::default();
        {
            let sink = last_error.clone();
            // TRX64_GPU_ERRORS=1: print every error in full (the status keeps only the last).
            let print = std::env::var_os("TRX64_GPU_ERRORS").is_some();
            device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
                if print {
                    eprintln!("[trx64-gpu] {e}");
                }
                *sink.lock().unwrap_or_else(|p| p.into_inner()) = Some(one_line(&e));
            }));
        }

        let caps = surface.get_capabilities(&adapter);
        // A non-sRGB swapchain: the palette is sRGB-encoded bytes and nothing blends, so
        // writing them through unchanged is exact (an sRGB view would double-encode).
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.remove_srgb_suffix() == *f)
            .unwrap_or(caps.formats[0]);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            present_mode: pick_present_mode(&caps, sync),
            desired_maximum_frame_latency: 1,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        if let Some(e) = try_configure(&surface, &device, &config) {
            return Err(format!("configure surface: {e}"));
        }

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("trx64-gpu shaders"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders.wgsl").into()),
        });

        // ── pass 1 ──
        let palette_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("palette"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Uint,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                uniform_entry(1),
            ],
        });
        let palette_pipeline = pipeline(&device, &shader, &palette_layout, "fs_palette", wgpu::TextureFormat::Rgba8Unorm, "palette");
        let palette_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("palette"),
            size: 16 * 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // ── pass 2 ──
        let scale_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scale"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                uniform_entry(3),
            ],
        });
        let scale_pipeline = pipeline(&device, &shader, &scale_layout, "fs_scale", config.format, "scale");
        let scale_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scale params"),
            size: std::mem::size_of::<ScaleParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = |filter: wgpu::FilterMode, label| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                mag_filter: filter,
                min_filter: filter,
                ..Default::default()
            })
        };
        #[cfg(feature = "shaders")]
        let copy_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("copy params"),
            size: std::mem::size_of::<ScaleParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let samp_nearest = sampler(wgpu::FilterMode::Nearest, "nearest");
        let samp_linear = sampler(wgpu::FilterMode::Linear, "linear");

        // Placeholder textures; `upload_indices` re-creates them at the canvas's size.
        let (index_tex, source_tex) = canvas_textures(&device, 1, 1);
        let palette_bind = palette_bind_group(&device, &palette_layout, &index_tex, &palette_buf);
        let scale_bind = scale_bind_group(&device, &scale_layout, &source_tex, &samp_nearest, &samp_linear, &scale_buf);

        let mut r = Renderer {
            surface,
            device,
            queue,
            config,
            caps,
            adapter_info,
            sync,
            look,
            palette_pipeline,
            palette_layout,
            palette_buf,
            index_tex,
            source_tex,
            palette_bind,
            scale_pipeline,
            scale_layout,
            scale_buf,
            scale_bind,
            samp_nearest,
            samp_linear,
            src_size: (1, 1),
            viewport: Rect { x: 0, y: 0, w: width, h: height },
            has_frame: false,
            needs_configure: false,
            last_error,
            frame_count: 0,
            #[cfg(feature = "shaders")]
            copy_buf,
            #[cfg(feature = "shaders")]
            shader: Default::default(),
            #[cfg(feature = "shaders")]
            shader_out: None,
        };
        r.set_palette(&[[0, 0, 0]; 16]);
        r.update_viewport();
        Ok(r)
    }

    pub fn info(&self) -> Info {
        Info {
            adapter: self.adapter_info.name.clone(),
            backend: format!("{:?}", self.adapter_info.backend),
            sync: self.sync,
            present_mode: format!("{:?}", self.config.present_mode),
            present_modes: self.caps.present_modes.iter().map(|m| format!("{m:?}")).collect(),
            surface: (self.config.width, self.config.height),
            viewport: self.viewport,
            last_error: self.last_error.lock().unwrap_or_else(|p| p.into_inner()).clone(),
        }
    }

    /// (Re)configure the swapchain. A failure is not fatal: it is recorded and retried
    /// before the next frame. Returns whether the surface is usable now.
    fn configure(&mut self) -> bool {
        match try_configure(&self.surface, &self.device, &self.config) {
            None => {
                self.needs_configure = false;
                true
            }
            Some(e) => {
                self.needs_configure = true;
                *self.last_error.lock().unwrap_or_else(|p| p.into_inner()) =
                    Some(format!("configure {}x{}: {e}", self.config.width, self.config.height));
                false
            }
        }
    }

    /// Does the surface offer the present mode `sync` needs? (`Vrr` falls back to
    /// `Mailbox`/`Fifo` when tearing is unavailable — then VRR cannot work.)
    pub fn supports(&self, sync: Sync) -> bool {
        self.caps.present_modes.contains(&wanted_present_mode(sync))
    }

    pub fn sync(&self) -> Sync {
        self.sync
    }

    pub fn set_sync(&mut self, sync: Sync) {
        self.sync = sync;
        let mode = pick_present_mode(&self.caps, sync);
        if mode != self.config.present_mode {
            self.config.present_mode = mode;
            self.configure();
        }
    }

    pub fn look(&self) -> Look {
        self.look
    }

    pub fn set_look(&mut self, look: Look) {
        self.look = look;
        self.update_viewport();
    }

    /// The window's drawable size changed (physical pixels).
    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return; // minimised: keep the old swapchain, `render` skips
        }
        if (width, height) != (self.config.width, self.config.height) {
            self.config.width = width;
            self.config.height = height;
            self.configure();
            self.update_viewport();
        }
    }

    /// The 16 RGB triplets the canvas indices refer to.
    pub fn set_palette(&mut self, rgb: &[[u8; 3]; 16]) {
        let mut data = [0f32; 64];
        for (i, c) in rgb.iter().enumerate() {
            data[i * 4] = c[0] as f32 / 255.0;
            data[i * 4 + 1] = c[1] as f32 / 255.0;
            data[i * 4 + 2] = c[2] as f32 / 255.0;
            data[i * 4 + 3] = 1.0;
        }
        self.queue.write_buffer(&self.palette_buf, 0, bytemuck::cast_slice(&data));
    }

    /// Upload one canvas: `width*height` palette indices (0..15), row-major.
    pub fn upload_indices(&mut self, indices: &[u8], width: u32, height: u32) {
        if width == 0 || height == 0 || indices.len() < (width * height) as usize {
            return;
        }
        if (width, height) != self.src_size {
            // A model switch (PAL ↔ NTSC) changes the canvas: new textures, new bindings.
            let (index_tex, source_tex) = canvas_textures(&self.device, width, height);
            self.palette_bind = palette_bind_group(&self.device, &self.palette_layout, &index_tex, &self.palette_buf);
            self.scale_bind = scale_bind_group(
                &self.device,
                &self.scale_layout,
                &source_tex,
                &self.samp_nearest,
                &self.samp_linear,
                &self.scale_buf,
            );
            self.index_tex = index_tex;
            self.source_tex = source_tex;
            self.src_size = (width, height);
            self.update_viewport();
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.index_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &indices[..(width * height) as usize],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width), rows_per_image: Some(height) },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.has_frame = true;
        self.frame_count = self.frame_count.wrapping_add(1);
    }

    // ── shaders (fork, P3) ──

    /// Start compiling a `.slangp` preset; it replaces the current look when ready (see
    /// [`shader_status`](Self::shader_status)). `overrides` sets parameters once loaded.
    pub fn load_shader(&mut self, path: &Path, overrides: HashMap<String, f32>) -> Result<(), String> {
        #[cfg(feature = "shaders")]
        {
            self.shader.load(path, &self.device, &self.queue, &self.adapter_info, overrides);
            Ok(())
        }
        #[cfg(not(feature = "shaders"))]
        {
            let _ = (path, overrides);
            Err("this build has no shader support (the trx64-gpu `shaders` feature)".into())
        }
    }

    /// Back to the plain scaler.
    pub fn clear_shader(&mut self) {
        #[cfg(feature = "shaders")]
        {
            self.shader.clear();
            self.shader_out = None;
        }
    }

    pub fn shader_status(&mut self) -> ShaderStatus {
        #[cfg(feature = "shaders")]
        {
            self.shader.poll();
            self.shader.status()
        }
        #[cfg(not(feature = "shaders"))]
        ShaderStatus::default()
    }

    /// The active preset's parameters and their current values.
    pub fn shader_params(&self) -> Vec<ShaderParam> {
        #[cfg(feature = "shaders")]
        return self.shader.params();
        #[cfg(not(feature = "shaders"))]
        Vec::new()
    }

    /// Set a parameter of the active preset (clamped to its range); returns the value set.
    pub fn set_shader_param(&mut self, id: &str, value: f32) -> Result<f32, String> {
        #[cfg(feature = "shaders")]
        return self.shader.set_param(id, value);
        #[cfg(not(feature = "shaders"))]
        {
            let _ = (id, value);
            Err("no shader loaded".into())
        }
    }

    /// Run the shader chain into the picture-sized texture. Returns whether it drew (the
    /// copy pass then shows that texture instead of scaling the canvas).
    #[cfg(feature = "shaders")]
    fn run_shader(&mut self, enc: &mut wgpu::CommandEncoder) -> bool {
        self.shader.poll();
        let v = self.viewport;
        if !self.has_frame || !self.shader.is_active() || v.w == 0 || v.h == 0 {
            return false;
        }
        if self.shader_out.as_ref().map(|o| o.2) != Some((v.w, v.h)) {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("shader output"),
                size: wgpu::Extent3d { width: v.w, height: v.h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.config.format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let bind = scale_bind_group(&self.device, &self.scale_layout, &tex, &self.samp_nearest, &self.samp_linear, &self.copy_buf);
            let params = ScaleParams {
                src_size: [v.w as f32, v.h as f32],
                out_size: [v.w as f32, v.h as f32],
                mode: 0,
                _pad: [0; 3],
            };
            self.queue.write_buffer(&self.copy_buf, 0, bytemuck::bytes_of(&params));
            self.shader_out = Some((tex, bind, (v.w, v.h)));
        }
        let Some((tex, _, size)) = &self.shader_out else { return false };
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        match self.shader.frame(&self.source_tex, &view, *size, self.config.format, enc, self.frame_count) {
            Ok(()) => true,
            Err(e) => {
                self.shader.fail(format!("shader dropped: {e}"));
                false
            }
        }
    }

    /// Draw the last uploaded canvas and present it. Returns when the present was
    /// queued — in [`Sync::Vsync`] that waits for the display.
    pub fn render(&mut self) -> Result<Presented, RenderError> {
        if self.config.width == 0 || self.config.height == 0 {
            return Err(RenderError::Skipped);
        }
        if self.needs_configure && !self.configure() {
            return Err(RenderError::Skipped);
        }
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => t,
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                // Still presentable; reconfigure afterwards so the next one is optimal.
                let p = self.draw_and_present(t);
                self.configure();
                return Ok(p);
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Err(RenderError::Skipped)
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.configure();
                return Err(RenderError::Reconfigured);
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                return Err(RenderError::Fatal("surface validation error".into()))
            }
        };
        Ok(self.draw_and_present(frame))
    }

    fn draw_and_present(&mut self, frame: wgpu::SurfaceTexture) -> Presented {
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let source_view = self.source_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });

        if self.has_frame {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("palette"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &source_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.palette_pipeline);
            pass.set_bind_group(0, &self.palette_bind, &[]);
            pass.draw(0..3, 0..1);
        }
        #[cfg(feature = "shaders")]
        let shaded = self.run_shader(&mut enc);
        #[cfg(not(feature = "shaders"))]
        let shaded = false;
        {
            #[cfg(feature = "shaders")]
            let bind = match (&self.shader_out, shaded) {
                (Some((_, b, _)), true) => b,
                _ => &self.scale_bind,
            };
            #[cfg(not(feature = "shaders"))]
            let bind = { let _ = shaded; &self.scale_bind };
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scale"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            if self.has_frame && self.viewport.w > 0 && self.viewport.h > 0 {
                let v = self.viewport;
                pass.set_viewport(v.x as f32, v.y as f32, v.w as f32, v.h as f32, 0.0, 1.0);
                pass.set_pipeline(&self.scale_pipeline);
                pass.set_bind_group(0, bind, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit(Some(enc.finish()));
        self.queue.present(frame);
        Presented { at: Instant::now() }
    }

    fn update_viewport(&mut self) {
        let (sw, sh) = self.src_size;
        self.viewport = place(self.config.width, self.config.height, sw, sh, self.look.par, self.look.scale);
        let params = ScaleParams {
            src_size: [sw as f32, sh as f32],
            out_size: [self.viewport.w as f32, self.viewport.h as f32],
            mode: match self.look.filter {
                Filter::Nearest => 0,
                Filter::SharpBilinear => 1,
            },
            _pad: [0; 3],
        };
        self.queue.write_buffer(&self.scale_buf, 0, bytemuck::bytes_of(&params));
    }
}

/// When `render` handed the frame to the swapchain.
#[derive(Clone, Copy, Debug)]
pub struct Presented {
    pub at: Instant,
}

fn wanted_present_mode(sync: Sync) -> wgpu::PresentMode {
    match sync {
        Sync::Vrr => wgpu::PresentMode::Immediate,
        Sync::Vsync => wgpu::PresentMode::Fifo,
        Sync::Mailbox => wgpu::PresentMode::Mailbox,
    }
}

/// The present mode for `sync`, or the nearest the surface offers. `Fifo` is the one
/// mode every surface must support.
fn pick_present_mode(caps: &wgpu::SurfaceCapabilities, sync: Sync) -> wgpu::PresentMode {
    let want = wanted_present_mode(sync);
    let order: &[wgpu::PresentMode] = match sync {
        Sync::Vrr => &[want, wgpu::PresentMode::Mailbox, wgpu::PresentMode::Fifo],
        Sync::Mailbox => &[want, wgpu::PresentMode::Immediate, wgpu::PresentMode::Fifo],
        Sync::Vsync => &[want],
    };
    order
        .iter()
        .copied()
        .find(|m| caps.present_modes.contains(m))
        .unwrap_or(wgpu::PresentMode::Fifo)
}

/// Device features: none for the plain scaler; with shaders, what RetroArch presets use
/// where the adapter has it (border clamping, float32 filtering, the pipeline cache).
fn wanted_features(adapter: &wgpu::Adapter) -> wgpu::Features {
    if cfg!(feature = "shaders") {
        adapter.features()
            & (wgpu::Features::ADDRESS_MODE_CLAMP_TO_BORDER
                | wgpu::Features::FLOAT32_FILTERABLE
                | wgpu::Features::PIPELINE_CACHE
                | wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
    } else {
        wgpu::Features::empty()
    }
}

/// Device limits: the adapter's own with shaders (multi-pass presets bind many textures),
/// otherwise the downlevel set at the adapter's resolution.
fn wanted_limits(adapter: &wgpu::Adapter) -> wgpu::Limits {
    if cfg!(feature = "shaders") {
        adapter.limits()
    } else {
        wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits())
    }
}

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::BindGroupLayout,
    fs: &str,
    format: wgpu::TextureFormat,
    label: &str,
) -> wgpu::RenderPipeline {
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[Some(layout)],
        ..Default::default()
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(&pl),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_fullscreen"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn canvas_textures(device: &wgpu::Device, width: u32, height: u32) -> (wgpu::Texture, wgpu::Texture) {
    let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
    let index = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("canvas indices"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Uint,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let source = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("canvas rgba"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        // COPY_SRC: a shader chain copies its input into the frame history.
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    (index, source)
}

fn palette_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    index_tex: &wgpu::Texture,
    palette_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    let view = index_tex.create_view(&wgpu::TextureViewDescriptor::default());
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("palette"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
            wgpu::BindGroupEntry { binding: 1, resource: palette_buf.as_entire_binding() },
        ],
    })
}

fn scale_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    source_tex: &wgpu::Texture,
    nearest: &wgpu::Sampler,
    linear: &wgpu::Sampler,
    params: &wgpu::Buffer,
) -> wgpu::BindGroup {
    let view = source_tex.create_view(&wgpu::TextureViewDescriptor::default());
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scale"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(nearest) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(linear) },
            wgpu::BindGroupEntry { binding: 3, resource: params.as_entire_binding() },
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wgsl_parses_and_validates() {
        // naga is wgpu's own front end: a shader that fails here fails at pipeline creation.
        let src = include_str!("shaders.wgsl");
        let module = wgpu::naga::front::wgsl::parse_str(src).expect("WGSL parses");
        wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .expect("WGSL validates");
    }

    #[test]
    fn scale_params_match_the_wgsl_uniform_layout() {
        // vec2 + vec2 + u32 + 3×u32 padding = 32 bytes, 16-aligned.
        assert_eq!(std::mem::size_of::<ScaleParams>(), 32);
    }

    #[test]
    fn backend_names_parse() {
        assert_eq!(BackendPref::parse("DX12"), Some(BackendPref::Dx12));
        assert_eq!(BackendPref::parse("vk"), Some(BackendPref::Vulkan));
        assert_eq!(BackendPref::parse("nope"), None);
    }
}
