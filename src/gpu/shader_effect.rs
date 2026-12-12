//! Nova renderer-extension effects. WGSL is compiled in build.rs by BMCBL's
//! gfx-shader-build; there is no runtime shader frontend, old GpuMesh3d path or
//! independent window renderer. Each window owns its pipelines and uniform slots.
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use gfx_core::{
    AddressMode, BackendKind, BindGroupDescriptor, BindGroupEntry, BindGroupId,
    BindGroupLayoutDescriptor, BindGroupLayoutEntry, BindGroupLayoutId, BindingResource,
    BindingType, BlendMode, BufferBinding, BufferDescriptor, BufferId, BufferUsage,
    ColorTargetState, DrawCommand, Extent2d, FilterMode, Format, MemoryLocation, Origin2d,
    PipelineLayoutDescriptor, PipelineLayoutId, PrimitiveTopology, RasterState, RenderCommand,
    RenderPassId, RenderPipelineDescriptor, RenderPipelineId, SamplerBinding, SamplerDescriptor,
    SamplerId, ShaderModuleDescriptor, ShaderModuleId, ShaderStage, ShaderStages, TextureBinding,
    TextureDataLayout, TextureDescriptor, TextureDimension, TextureId, TextureUsage,
    TextureViewDescriptor, TextureViewId, TextureWriteDescriptor, bind_group_list,
};
use gpui::{
    AnyElement, ExtensionDevice, RendererExtension, RendererExtensionContext,
    RendererExtensionPass, RendererExtensionRenderer, Window, canvas, prelude::*,
};

use super::glass_preblur::GlassPreblur;

mod shaders {
    #![allow(dead_code)]
    include!(concat!(env!("OUT_DIR"), "/shaders_bytes.rs"));
}

/// A renderer-owned full-screen shader; geometry is generated from vertex_index.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ShaderKind {
    Fluid,
    MeshGradient,
    LiquidGlass,
    StageBreath,
    StageSpectrum,
    StageGlow,
}

impl ShaderKind {
    fn entries(self) -> (&'static str, &'static str) {
        match self {
            Self::Fluid => ("vs_shader_effect", "fs_apple_fluid_opaque"),
            Self::MeshGradient => ("vs_mesh_gradient", "fs_mesh_gradient"),
            Self::LiquidGlass => ("vs_liquid_glass", "fs_liquid_glass"),
            Self::StageBreath => ("vs_stage_breath", "fs_stage_breath"),
            Self::StageSpectrum => ("vs_stage_spectrum", "fs_stage_spectrum"),
            Self::StageGlow => ("vs_stage_glow", "fs_stage_glow"),
        }
    }
}

/// Per-draw parameters owned by the GPU consumer. Nova appends bounds, viewport,
/// frame time and (for the liquid-glass material) the merged droplet field.
/// The full constant block is 512 bytes so D3D12 never sees a sub-256-byte
/// constant-buffer binding; the material packet occupies the first 272 bytes.
pub(crate) const SHADER_EXTRA_COLUMNS: usize = 24;

/// Four parameter columns, bounds, viewport and every material column.
const EFFECT_UNIFORM_VALUES: usize = 4 * 4 + 4 + 4 + SHADER_EXTRA_COLUMNS * 4;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ShaderParams16 {
    columns: [[f32; 4]; 4],
    /// Material columns appended after bounds/viewport: glass/tint/finish and
    /// eight droplets. Plain fluid effects leave this zeroed.
    extra: [[f32; 4]; SHADER_EXTRA_COLUMNS],
}

impl ShaderParams16 {
    pub(crate) const fn from_columns(columns: [[f32; 4]; 4]) -> Self {
        Self {
            columns,
            extra: [[0.0; 4]; SHADER_EXTRA_COLUMNS],
        }
    }

    pub(crate) const fn with_extra(mut self, extra: [[f32; 4]; SHADER_EXTRA_COLUMNS]) -> Self {
        self.extra = extra;
        self
    }

    pub(crate) fn extra(&self) -> &[[f32; 4]; SHADER_EXTRA_COLUMNS] {
        &self.extra
    }

    pub(crate) fn columns(&self) -> &[[f32; 4]; 4] {
        &self.columns
    }
}

/// Optional host-owned backdrop snapshot for the unified glass material.
///
/// A producer supplies an immutable RGBA8 image snapshot; the renderer uploads
/// new generations and optionally preblurs them in an FP16 GPU attachment. The transparent
/// desktop-lyrics window passes `None`: it never captures or uploads CPU pixels,
/// and the host compositor transmits the real desktop through the window. The
/// shared 1x1 fallback binding keeps the pipeline valid in that path.
#[derive(Clone, Debug)]
pub(crate) struct ShaderBackdrop {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    /// Glass element origin inside the captured crop, in logical pixels.
    pub origin_in_overlay: [f32; 2],
    /// Crop size in logical pixels.
    pub size: [f32; 2],
    /// Tightly packed RGBA8, top-left origin.
    pub data: Arc<[u8]>,
}

pub(crate) fn next_shader_effect_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The UI only publishes immutable values; Native GPUI owns every GPU object.
#[derive(Clone)]
struct EffectSnapshot {
    id: u64,
    kind: ShaderKind,
    params: ShaderParams16,
    running: bool,
    backdrop: Option<Arc<ShaderBackdrop>>,
    sample_time: Instant,
}

impl RendererExtension for EffectSnapshot {
    fn is_time_dependent(&self) -> bool {
        self.running
    }

    fn create_renderer(
        &self,
        device: &mut dyn ExtensionDevice,
        context: RendererExtensionContext,
    ) -> gpui::Result<Box<dyn RendererExtensionRenderer>> {
        Ok(Box::new(EffectRenderer::new(device, context)?))
    }
}

/// Draw in the host compositor pass, with no duplicate swapchain or CPU staging image.
pub(crate) fn shader_effect_canvas(
    kind: ShaderKind,
    id: u64,
    params: ShaderParams16,
    backdrop: Option<Arc<ShaderBackdrop>>,
    running: bool,
) -> AnyElement {
    let input = Arc::new(EffectSnapshot {
        id,
        kind,
        params,
        running,
        backdrop,
        sample_time: Instant::now(),
    });
    canvas(
        |bounds, _window, _cx| bounds,
        move |bounds, _prepaint, window: &mut Window, _cx| {
            window.paint_renderer_extension(bounds, input.clone());
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

struct Program {
    vertex: ShaderModuleId,
    fragment: ShaderModuleId,
    pipeline: RenderPipelineId,
}

// Keep a stable slot for each mounted effect while allowing removed popup/views
// to return their GPU allocations without waiting for the entire window to close.
struct BackdropTexture {
    texture: TextureId,
    view: TextureViewId,
    width: u32,
    height: u32,
    generation: u64,
}

struct UniformSlot {
    buffer: BufferId,
    group: BindGroupId,
    last_used: Instant,
    bound_view: TextureViewId,
    backdrop: Option<BackdropTexture>,
    droplets: DropletMotion,
    glass_spring: GlassSpring,
    preblur: Option<GlassPreblur>,
}

/// Underdamped response sampled at presentation time. Retargeting preserves
/// position and velocity, so rapid hover/press/release never restarts at zero.
#[derive(Default)]
struct GlassSpring {
    position: f32,
    velocity: f32,
    target: f32,
    last_sample: Option<Instant>,
}

impl GlassSpring {
    fn sample(&mut self, target: f32, now: Instant, running: bool) -> f32 {
        if !running {
            self.position = target;
            self.velocity = 0.0;
            self.target = target;
            self.last_sample = Some(now);
            return target;
        }
        if let Some(last) = self.last_sample {
            let dt = now.saturating_duration_since(last).as_secs_f32().min(1.0);
            let decay = 13.0;
            let frequency = 16.0;
            let a = self.position - self.target;
            let b = (self.velocity + decay * a) / frequency;
            let (sin, cos) = (frequency * dt).sin_cos();
            let envelope = (-decay * dt).exp();
            let displacement = a * cos + b * sin;
            self.position = self.target + envelope * displacement;
            self.velocity = envelope * (frequency * (b * cos - a * sin) - decay * displacement);
        }
        self.target = target;
        self.last_sample = Some(now);
        self.position
    }
}

/// Renderer-owned spring state for the liquid-glass droplet layer. Advancing it
/// touches one uniform block; it never invalidates layout, prepaint or the scene.
const GLASS_DROPLET_CAPACITY: usize = 8;

#[derive(Clone, Copy, Default)]
struct DropletSpring {
    position: [f32; 2],
    velocity: [f32; 2],
    height: f32,
    height_velocity: f32,
    initialized: bool,
}

struct DropletMotion {
    springs: [DropletSpring; GLASS_DROPLET_CAPACITY],
    last_time: Option<Instant>,
    origin: Option<Instant>,
}

impl Default for DropletMotion {
    fn default() -> Self {
        Self {
            springs: [DropletSpring::default(); GLASS_DROPLET_CAPACITY],
            last_time: None,
            origin: None,
        }
    }
}

fn spring_step(position: &mut f32, velocity: &mut f32, target: f32, stiffness: f32, dt: f32) {
    if dt <= 0.0 {
        return;
    }
    let damping = 2.0 * stiffness.sqrt() * 0.9;
    let acceleration = stiffness * (target - *position) - damping * *velocity;
    *velocity += acceleration * dt;
    *position += *velocity * dt;
}

fn spring_step_vec2(
    position: &mut [f32; 2],
    velocity: &mut [f32; 2],
    target: [f32; 2],
    stiffness: f32,
    dt: f32,
) {
    for axis in 0..2 {
        spring_step(
            &mut position[axis],
            &mut velocity[axis],
            target[axis],
            stiffness,
            dt,
        );
    }
}

/// Advances the droplet layer and returns the uniform block for this frame.
/// Targets come from the immutable UI snapshot; the renderer owns only the
/// continuously changing native geometry record.
fn advance_droplets(
    motion: &mut DropletMotion,
    params: &ShaderParams16,
    now: Instant,
    running: bool,
) -> ShaderParams16 {
    let extra = *params.extra();
    let mut animated_extra = extra;
    let count = (extra[0][0].max(0.0) as usize).min(GLASS_DROPLET_CAPACITY);

    let dt = motion
        .last_time
        .map(|last| now.saturating_duration_since(last).as_secs_f32())
        .unwrap_or(0.0)
        .clamp(0.0, 0.05);
    motion.last_time = Some(now);
    let origin = *motion.origin.get_or_insert(now);
    let elapsed = now.saturating_duration_since(origin).as_secs_f32();

    for index in 0..count {
        let base = [extra[3 + index][0], extra[3 + index][1]];
        let radius = extra[3 + index][2].max(0.5);
        let target_height = extra[3 + index][3];
        // Each droplet's anchor slowly orbits. Neighbouring orbits cross, so
        // the smooth height fusion splits and merges the caps like a liquid.
        let phase = elapsed * (0.85 + index as f32 * 0.13) + index as f32 * 2.399;
        let anchor = [
            base[0] + phase.cos() * radius * 0.55,
            base[1] + (phase * 0.83).sin() * radius * 0.32,
        ];
        let spring = &mut motion.springs[index];
        if !spring.initialized || !running {
            spring.position = anchor;
            spring.velocity = [0.0, 0.0];
            spring.height = target_height;
            spring.height_velocity = 0.0;
            spring.initialized = true;
            animated_extra[3 + index] = [anchor[0], anchor[1], radius, target_height];
            continue;
        }
        spring_step_vec2(&mut spring.position, &mut spring.velocity, anchor, 42.0, dt);
        spring_step(
            &mut spring.height,
            &mut spring.height_velocity,
            target_height,
            46.0,
            dt,
        );
        animated_extra[3 + index] = [
            spring.position[0],
            spring.position[1],
            radius,
            spring.height,
        ];
    }

    ShaderParams16::from_columns(params.columns).with_extra(animated_extra)
}

const MAX_EFFECT_UNIFORM_SLOTS: usize = 16;
const EFFECT_SLOT_SWEEP_INTERVAL: Duration = Duration::from_secs(5);
const EFFECT_SLOT_IDLE_TTL: Duration = Duration::from_secs(30);
const EFFECT_SLOT_OVERFLOW_IDLE: Duration = Duration::from_secs(2);

fn should_evict_effect_slot(last_used: Instant, now: Instant, over_budget: bool) -> bool {
    let idle = now.saturating_duration_since(last_used);
    idle >= EFFECT_SLOT_IDLE_TTL || (over_budget && idle >= EFFECT_SLOT_OVERFLOW_IDLE)
}

struct EffectRenderer {
    layout: BindGroupLayoutId,
    pipeline_layout: PipelineLayoutId,
    render_pass: RenderPassId,
    format: Format,
    viewport: gfx_core::Extent2d,
    programs: HashMap<ShaderKind, Program>,
    slots: HashMap<(ShaderKind, u64), UniformSlot>,
    last_slot_sweep: Option<Instant>,
    preblur_passes: Vec<RendererExtensionPass>,
    pending_preblur: Vec<((ShaderKind, u64), (u64, u32))>,
    preblur_unavailable: bool,
    fallback_texture: TextureId,
    fallback_view: TextureViewId,
    sampler: SamplerId,
}

pub(super) fn embedded_shader(
    backend: BackendKind,
    stage: ShaderStage,
    entry: &str,
) -> gpui::Result<gfx_core::ShaderBinary> {
    let artifact = match backend {
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        BackendKind::OpenGl => shaders::yinqidao_effects_opengl_shader(entry),
        #[cfg(target_os = "android")]
        BackendKind::OpenGl => shaders::yinqidao_effects_opengl_es_shader(entry),
        #[cfg(target_os = "windows")]
        BackendKind::Dx11 => shaders::yinqidao_effects_dx11_shader(entry),
        #[cfg(target_os = "windows")]
        BackendKind::Dx12 => shaders::yinqidao_effects_dx12_shader(entry),
        #[cfg(target_os = "macos")]
        BackendKind::Metal => shaders::yinqidao_effects_metal_shader(entry),
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android"))]
        BackendKind::Vulkan => shaders::yinqidao_effects_vulkan_shader(entry),
        _ => None,
    };
    let artifact = artifact.ok_or_else(|| {
        anyhow::anyhow!("YinQiDao native shader {entry} is unavailable for {backend:?}")
    })?;
    Ok(artifact.to_binary(stage, entry)?)
}

pub(super) fn create_effect_bind_group(
    device: &mut dyn ExtensionDevice,
    layout: BindGroupLayoutId,
    buffer: BufferId,
    view: TextureViewId,
    sampler: SamplerId,
) -> gpui::Result<BindGroupId> {
    device
        .create_bind_group(&BindGroupDescriptor {
            label: Some("YinQiDao effect resources".into()),
            layout,
            entries: vec![
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer,
                        offset: 0,
                        size: 512,
                        stride: None,
                    }),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Texture(TextureBinding { texture_view: view }),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::Sampler(SamplerBinding { sampler }),
                },
            ],
        })
        .map_err(Into::into)
}

fn write_backdrop(
    device: &mut dyn ExtensionDevice,
    texture: TextureId,
    backdrop: &ShaderBackdrop,
) -> gpui::Result<()> {
    device.write_texture(
        TextureWriteDescriptor {
            texture,
            mip_level: 0,
            layout: TextureDataLayout::new(0, backdrop.width * 4, backdrop.height)?,
            origin: Origin2d::ZERO,
            size: Extent2d::new(backdrop.width, backdrop.height)?,
        },
        backdrop.data.as_ref(),
    )?;
    Ok(())
}

impl EffectRenderer {
    fn new(
        device: &mut dyn ExtensionDevice,
        context: RendererExtensionContext,
    ) -> gpui::Result<Self> {
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("YinQiDao shader effects resources".into()),
            entries: vec![
                BindGroupLayoutEntry {
                    binding: 0,
                    binding_type: BindingType::UniformBuffer,
                    stages: ShaderStages::VERTEX | ShaderStages::FRAGMENT,
                },
                BindGroupLayoutEntry {
                    binding: 1,
                    binding_type: BindingType::SampledTexture,
                    stages: ShaderStages::FRAGMENT,
                },
                BindGroupLayoutEntry {
                    binding: 2,
                    binding_type: BindingType::Sampler,
                    stages: ShaderStages::FRAGMENT,
                },
            ],
        })?;
        let pipeline_layout = match device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("YinQiDao native effects pipeline".into()),
            bind_group_layouts: vec![layout],
        }) {
            Ok(layout) => layout,
            Err(error) => {
                let _ = device.destroy_bind_group_layout(layout);
                return Err(error.into());
            }
        };
        let fallback_texture = match device.create_texture(&TextureDescriptor {
            label: Some("YinQiDao fallback backdrop".into()),
            size: Extent2d::new(1, 1)?,
            mip_level_count: 1,
            format: Format::Rgba8Unorm,
            usage: TextureUsage::SAMPLED | TextureUsage::COPY_DST,
            memory_location: if cfg!(target_os = "android") { MemoryLocation::GpuOnly } else { MemoryLocation::CpuToGpu },
            dimension: TextureDimension::D2,
            sample_count: 1,
        }) {
            Ok(texture) => texture,
            Err(error) => {
                let _ = device.destroy_pipeline_layout(pipeline_layout);
                let _ = device.destroy_bind_group_layout(layout);
                return Err(error.into());
            }
        };
        let fallback_view = device.create_texture_view(&TextureViewDescriptor {
            label: Some("YinQiDao fallback backdrop view".into()),
            texture: fallback_texture,
            base_mip_level: 0,
            mip_level_count: 1,
            format: Format::Rgba8Unorm,
        })?;
        let sampler = device.create_sampler(&SamplerDescriptor {
            label: Some("YinQiDao glass backdrop sampler".into()),
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_filter: FilterMode::Linear,
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            ..SamplerDescriptor::default()
        })?;
        device.write_texture(
            TextureWriteDescriptor {
                texture: fallback_texture,
                mip_level: 0,
                layout: TextureDataLayout::new(0, 4, 1)?,
                origin: Origin2d::ZERO,
                size: Extent2d::new(1, 1)?,
            },
            &[255, 255, 255, 255],
        )?;
        Ok(Self {
            layout,
            pipeline_layout,
            render_pass: context.render_pass(),
            format: context.color_format(),
            viewport: context.viewport(),
            programs: HashMap::new(),
            slots: HashMap::new(),
            last_slot_sweep: None,
            preblur_passes: Vec::new(),
            pending_preblur: Vec::new(),
            preblur_unavailable: false,
            fallback_texture,
            fallback_view,
            sampler,
        })
    }

    fn ensure_pipeline(
        &mut self,
        kind: ShaderKind,
        device: &mut dyn ExtensionDevice,
        context: &RendererExtensionContext,
    ) -> gpui::Result<RenderPipelineId> {
        if self.render_pass != context.render_pass()
            || self.format != context.color_format()
            || self.viewport != context.viewport()
        {
            for (_, program) in self.programs.drain() {
                device.destroy_render_pipeline(program.pipeline)?;
                device.destroy_shader_module(program.vertex)?;
                device.destroy_shader_module(program.fragment)?;
            }
            self.render_pass = context.render_pass();
            self.format = context.color_format();
            self.viewport = context.viewport();
        }
        if let Some(program) = self.programs.get(&kind) {
            return Ok(program.pipeline);
        }
        let (vs_entry, fs_entry) = kind.entries();
        let vertex = device.create_shader_module(&ShaderModuleDescriptor {
            label: Some(format!("YinQiDao {vs_entry}")),
            binary: embedded_shader(context.backend_kind(), ShaderStage::Vertex, vs_entry)?,
        })?;
        let fragment = match device.create_shader_module(&ShaderModuleDescriptor {
            label: Some(format!("YinQiDao {fs_entry}")),
            binary: embedded_shader(context.backend_kind(), ShaderStage::Fragment, fs_entry)?,
        }) {
            Ok(fragment) => fragment,
            Err(error) => {
                let _ = device.destroy_shader_module(vertex);
                return Err(error.into());
            }
        };
        let pipeline = device.create_render_pipeline(
            &RenderPipelineDescriptor {
                label: Some(format!("YinQiDao {fs_entry} pipeline")),
                vertex_shader: vertex,
                vertex_entry_point: vs_entry.into(),
                fragment_shader: fragment,
                fragment_entry_point: fs_entry.into(),
                vertex_buffers: Vec::new(),
                render_pass: context.render_pass(),
                pipeline_layout: Some(self.pipeline_layout),
                color_targets: vec![ColorTargetState::new(
                    context.color_format(),
                    match kind {
                        ShaderKind::Fluid | ShaderKind::MeshGradient => BlendMode::Replace,
                        ShaderKind::LiquidGlass
                        | ShaderKind::StageBreath
                        | ShaderKind::StageSpectrum
                        | ShaderKind::StageGlow => BlendMode::PremultipliedAlpha,
                    },
                )],
                primitive_topology: PrimitiveTopology::TriangleList,
                raster: RasterState {
                    front_face: gfx_core::FrontFace::Ccw,
                    cull_mode: None,
                },
                depth_state: None,
            },
            context.viewport(),
        );
        let pipeline = match pipeline {
            Ok(pipeline) => pipeline,
            Err(error) => {
                let _ = device.destroy_shader_module(fragment);
                let _ = device.destroy_shader_module(vertex);
                return Err(error.into());
            }
        };
        self.programs.insert(
            kind,
            Program {
                vertex,
                fragment,
                pipeline,
            },
        );
        Ok(pipeline)
    }

    /// Sweep only at coarse intervals, at the start of rendering an effect.
    /// The 2-second overflow grace prevents destroying bindings still used by
    /// the current/in-flight GPU frame.
    fn sweep_uniform_slots(
        &mut self,
        now: Instant,
        device: &mut dyn ExtensionDevice,
    ) -> gpui::Result<()> {
        if self
            .last_slot_sweep
            .is_some_and(|last| now.saturating_duration_since(last) < EFFECT_SLOT_SWEEP_INTERVAL)
        {
            return Ok(());
        }
        self.last_slot_sweep = Some(now);

        let mut candidates: Vec<_> = self
            .slots
            .iter()
            .map(|(key, slot)| (*key, slot.last_used))
            .collect();
        candidates.sort_unstable_by_key(|(_, last_used)| *last_used);
        let over_budget = candidates.len().saturating_sub(MAX_EFFECT_UNIFORM_SLOTS);
        for (position, (key, last_used)) in candidates.into_iter().enumerate() {
            if !should_evict_effect_slot(last_used, now, position < over_budget) {
                continue;
            }
            if let Some(slot) = self.slots.remove(&key) {
                if let Some(preblur) = slot.preblur {
                    preblur.destroy(device);
                }
                device.destroy_bind_group(slot.group)?;
                device.destroy_buffer(slot.buffer)?;
                if let Some(backdrop) = slot.backdrop {
                    device.destroy_texture_view(backdrop.view)?;
                    device.destroy_texture(backdrop.texture)?;
                }
            }
        }
        Ok(())
    }

    fn uniform_slot(
        &mut self,
        id: (ShaderKind, u64),
        backdrop: Option<&ShaderBackdrop>,
        now: Instant,
        device: &mut dyn ExtensionDevice,
    ) -> gpui::Result<&mut UniformSlot> {
        use std::collections::hash_map::Entry;
        let layout = self.layout;
        let fallback_view = self.fallback_view;
        let sampler = self.sampler;
        match self.slots.entry(id) {
            Entry::Occupied(slot) => {
                let slot = slot.into_mut();
                slot.last_used = now;
                Self::ensure_backdrop(slot, backdrop, device, layout, fallback_view, sampler)?;
                Ok(slot)
            }
            Entry::Vacant(slot) => {
                // D3D constant buffers are 256-byte aligned; 512 holds the 272-byte packet.
                const BUFFER_BYTES: u64 = 512;
                let buffer = device.create_buffer(&BufferDescriptor {
                    label: Some("YinQiDao effect uniforms".into()),
                    size: BUFFER_BYTES,
                    usage: BufferUsage::UNIFORM | BufferUsage::COPY_DST,
                    memory_location: MemoryLocation::CpuToGpu,
                })?;
                let group = match create_effect_bind_group(
                    device,
                    layout,
                    buffer,
                    fallback_view,
                    sampler,
                ) {
                    Ok(group) => group,
                    Err(error) => {
                        let _ = device.destroy_buffer(buffer);
                        return Err(error);
                    }
                };
                let slot = slot.insert(UniformSlot {
                    buffer,
                    group,
                    last_used: now,
                    bound_view: fallback_view,
                    backdrop: None,
                    droplets: DropletMotion::default(),
                    glass_spring: GlassSpring::default(),
                    preblur: None,
                });
                Self::ensure_backdrop(slot, backdrop, device, layout, fallback_view, sampler)?;
                Ok(slot)
            }
        }
    }

    fn ensure_backdrop(
        slot: &mut UniformSlot,
        backdrop: Option<&ShaderBackdrop>,
        device: &mut dyn ExtensionDevice,
        layout: BindGroupLayoutId,
        fallback_view: TextureViewId,
        sampler: SamplerId,
    ) -> gpui::Result<()> {
        let Some(backdrop) = backdrop.filter(|backdrop| {
            backdrop.width > 0
                && backdrop.height > 0
                && backdrop.data.len() == backdrop.width as usize * backdrop.height as usize * 4
        }) else {
            if slot.bound_view != fallback_view {
                let group =
                    create_effect_bind_group(device, layout, slot.buffer, fallback_view, sampler)?;
                let old = std::mem::replace(&mut slot.group, group);
                device.destroy_bind_group(old)?;
                slot.bound_view = fallback_view;
            }
            if let Some(preblur) = slot.preblur.take() {
                preblur.destroy(device);
            }
            if let Some(old) = slot.backdrop.take() {
                device.destroy_texture_view(old.view)?;
                device.destroy_texture(old.texture)?;
            }
            return Ok(());
        };

        let recreate = slot.backdrop.as_ref().is_none_or(|current| {
            current.width != backdrop.width || current.height != backdrop.height
        });
        if recreate {
            let texture = device.create_texture(&TextureDescriptor {
                label: Some("YinQiDao glass backdrop".into()),
                size: Extent2d::new(backdrop.width, backdrop.height)?,
                mip_level_count: 1,
                format: Format::Rgba8Unorm,
                usage: TextureUsage::SAMPLED | TextureUsage::COPY_DST,
                memory_location: if cfg!(target_os = "android") { MemoryLocation::GpuOnly } else { MemoryLocation::CpuToGpu },
                dimension: TextureDimension::D2,
                sample_count: 1,
            })?;
            let view = match device.create_texture_view(&TextureViewDescriptor {
                label: Some("YinQiDao glass backdrop view".into()),
                texture,
                base_mip_level: 0,
                mip_level_count: 1,
                format: Format::Rgba8Unorm,
            }) {
                Ok(view) => view,
                Err(error) => {
                    let _ = device.destroy_texture(texture);
                    return Err(error.into());
                }
            };
            if let Err(error) = write_backdrop(device, texture, backdrop) {
                let _ = device.destroy_texture_view(view);
                let _ = device.destroy_texture(texture);
                return Err(error);
            }
            let group = match create_effect_bind_group(device, layout, slot.buffer, view, sampler) {
                Ok(group) => group,
                Err(error) => {
                    let _ = device.destroy_texture_view(view);
                    let _ = device.destroy_texture(texture);
                    return Err(error);
                }
            };
            let old_group = std::mem::replace(&mut slot.group, group);
            device.destroy_bind_group(old_group)?;
            slot.bound_view = view;
            if let Some(preblur) = slot.preblur.take() {
                preblur.destroy(device);
            }
            let old = slot.backdrop.replace(BackdropTexture {
                texture,
                view,
                width: backdrop.width,
                height: backdrop.height,
                generation: backdrop.generation,
            });
            if let Some(old) = old {
                device.destroy_texture_view(old.view)?;
                device.destroy_texture(old.texture)?;
            }
        } else if let Some(current) = slot.backdrop.as_mut()
            && current.generation != backdrop.generation
        {
            write_backdrop(device, current.texture, backdrop)?;
            current.generation = backdrop.generation;
        }
        Ok(())
    }

    fn write_parameters(
        params: &ShaderParams16,
        running: bool,
        sample_time: Instant,
        context: &RendererExtensionContext,
    ) -> [u8; 512] {
        let bounds = context.bounds();
        let mut values = [0.0_f32; EFFECT_UNIFORM_VALUES];
        for (column, items) in params.columns.iter().enumerate() {
            values[column * 4..column * 4 + 4].copy_from_slice(items);
        }
        values[16] = f64::from(bounds.origin.x) as f32;
        values[17] = f64::from(bounds.origin.y) as f32;
        values[18] = f64::from(bounds.size.width) as f32;
        values[19] = f64::from(bounds.size.height) as f32;
        values[20] = context.viewport().width() as f32;
        values[21] = context.viewport().height() as f32;
        // One compositor-owned clock; no view notifications and no extra RAF timer.
        let elapsed = if running {
            context
                .frame_time()
                .saturating_duration_since(sample_time)
                .as_secs_f32()
        } else {
            0.0
        };
        // Use the actual GPU presentation time. Quantizing to 60 Hz made a
        // 59.94/75/120 Hz display repeat or skip fluid samples, especially
        // after DWM changed cadence on focus loss. The renderer already owns
        // frame pacing, so a second time quantizer adds jitter but saves no GPU work.
        values[22] = elapsed.rem_euclid(21_600.0);
        for (column, items) in params.extra.iter().enumerate() {
            let base = 24 + column * 4;
            values[base..base + 4].copy_from_slice(items);
        }
        let mut bytes = [0_u8; 512];
        for (index, value) in values.into_iter().enumerate() {
            bytes[index * 4..][..4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }
}

impl RendererExtensionRenderer for EffectRenderer {
    fn render(
        &mut self,
        extension: &dyn RendererExtension,
        device: &mut dyn ExtensionDevice,
        context: RendererExtensionContext,
        steps: &mut Vec<RenderCommand>,
    ) -> gpui::Result<()> {
        let input = extension
            .downcast_ref::<EffectSnapshot>()
            .ok_or_else(|| anyhow::anyhow!("unexpected native shader effect type"))?;
        let pipeline = self.ensure_pipeline(input.kind, device, &context)?;
        let now = context.frame_time();
        self.sweep_uniform_slots(now, device)?;
        let key = (input.kind, input.id);
        let allow_preblur = !self.preblur_unavailable;
        let layout = self.layout;
        let pipeline_layout = self.pipeline_layout;
        let sampler = self.sampler;
        let preblur_pending = self.pending_preblur.iter().any(|(id, _)| *id == key);
        let slot = self.uniform_slot(key, input.backdrop.as_deref(), now, device)?;
        // The renderer owner advances interaction; only the constant block changes.
        let mut params = input.params;
        if input.kind == ShaderKind::LiquidGlass {
            params = advance_droplets(&mut slot.droplets, &params, now, input.running);
            params.extra[11][0] = slot
                .glass_spring
                .sample(params.extra[11][0], now, input.running);
        }
        let buffer = slot.buffer;
        let mut group = slot.group;
        let mut producer = None;
        let mut preblur_failed = None;
        if input.kind == ShaderKind::LiquidGlass && params.extra[0][3] == 1.0 {
            if let Some(source) = slot.backdrop.as_ref() {
                // A stable host generation already owns its blurred pixels. Pointer motion
                // and repaint do not repeatedly blur a static snapshot.
                if allow_preblur && params.extra[0][2] > 0.25 {
                    if slot.preblur.is_none() {
                        match GlassPreblur::new(
                            device,
                            &context,
                            source.view,
                            source.width,
                            source.height,
                            layout,
                            pipeline_layout,
                            buffer,
                            sampler,
                        ) {
                            Ok(preblur) => slot.preblur = Some(preblur),
                            Err(error) => preblur_failed = Some(error),
                        }
                    }
                    if let Some(preblur) = slot.preblur.as_ref() {
                        debug_assert_eq!(preblur.source, source.view);
                        let blur = params.extra[0][2];
                        let snapshot_key = (source.generation, blur.to_bits());
                        if preblur.accepted_key != Some(snapshot_key) && !preblur_pending {
                            producer = Some((preblur.plan(group), snapshot_key));
                        }
                        group = preblur.consumer();
                        params.extra[11][1] = blur;
                        params.extra[0][2] = 0.0; // one bilinear sample in the lens pixel shader
                    }
                }
            } else {
                // Malformed source metadata must not turn the surface into black glass.
                params.extra[0][3] = 0.0;
            }
        }
        if let Some(error) = preblur_failed {
            self.preblur_unavailable = true;
            tracing::warn!(%error, "FP16 glass backdrop unavailable; using direct GPU sampling");
        }
        device.write_buffer(
            buffer,
            0,
            &Self::write_parameters(&params, input.running, input.sample_time, &context),
        )?;
        if let Some((pass, generation)) = producer {
            self.preblur_passes.push(pass);
            self.pending_preblur.push((key, generation));
        }
        steps.push(RenderCommand::Draw(DrawCommand {
            pipeline,
            bind_groups: bind_group_list([group]),
            vertex_count: 6,
            first_vertex: 0,
            instance_count: 1,
            first_instance: 0,
            scissor: None,
        }));
        Ok(())
    }

    fn drain_render_passes(&mut self, passes: &mut Vec<RendererExtensionPass>) {
        passes.append(&mut self.preblur_passes);
    }

    fn render_passes_submitted(&mut self) {
        for (key, generation) in self.pending_preblur.drain(..) {
            if let Some(preblur) = self
                .slots
                .get_mut(&key)
                .and_then(|slot| slot.preblur.as_mut())
            {
                preblur.accepted_key = Some(generation);
                tracing::debug!(
                    snapshot = generation.0,
                    "liquid glass FP16 backdrop submitted"
                );
            }
        }
    }

    fn render_passes_abandoned(&mut self, _may_have_submitted: bool) {
        self.preblur_passes.clear();
        self.pending_preblur.clear();
    }

    fn destroy(&mut self, device: &mut dyn ExtensionDevice) -> gpui::Result<()> {
        self.preblur_passes.clear();
        self.pending_preblur.clear();
        for (_, slot) in self.slots.drain() {
            if let Some(preblur) = slot.preblur {
                preblur.destroy(device);
            }
            device.destroy_bind_group(slot.group)?;
            device.destroy_buffer(slot.buffer)?;
            if let Some(backdrop) = slot.backdrop {
                device.destroy_texture_view(backdrop.view)?;
                device.destroy_texture(backdrop.texture)?;
            }
        }
        device.destroy_sampler(self.sampler)?;
        device.destroy_texture_view(self.fallback_view)?;
        device.destroy_texture(self.fallback_texture)?;
        for (_, program) in self.programs.drain() {
            device.destroy_render_pipeline(program.pipeline)?;
            device.destroy_shader_module(program.vertex)?;
            device.destroy_shader_module(program.fragment)?;
        }
        device.destroy_pipeline_layout(self.pipeline_layout)?;
        device.destroy_bind_group_layout(self.layout)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_uniform_slots_expire_without_eviction_of_live_effects() {
        let now = Instant::now();
        assert!(!should_evict_effect_slot(
            now - Duration::from_secs(1),
            now,
            true
        ));
        assert!(should_evict_effect_slot(
            now - Duration::from_secs(3),
            now,
            true
        ));
        assert!(!should_evict_effect_slot(
            now - Duration::from_secs(3),
            now,
            false
        ));
        assert!(should_evict_effect_slot(
            now - Duration::from_secs(31),
            now,
            false
        ));
    }

    #[test]
    fn uniform_packet_fits_the_512_byte_constant_block() {
        assert_eq!(std::mem::size_of::<[[f32; 4]; 4]>(), 64);
        let packet_bytes = (4 + SHADER_EXTRA_COLUMNS + 2) * 16;
        assert_eq!(
            std::mem::size_of::<[[f32; 4]; SHADER_EXTRA_COLUMNS]>(),
            SHADER_EXTRA_COLUMNS * 16
        );
        assert!(packet_bytes <= 512);
    }

    #[test]
    fn critically_damped_droplet_spring_settles_on_target() {
        let mut position = 0.0;
        let mut velocity = 0.0;
        for _ in 0..600 {
            spring_step(&mut position, &mut velocity, 10.0, 42.0, 1.0 / 120.0);
        }
        assert!((position - 10.0).abs() < 0.01);
        assert!(velocity.abs() < 0.1);
    }

    #[test]
    fn glass_droplet_layer_advances_geometry_without_touching_material_columns() {
        let now = Instant::now();
        let mut motion = DropletMotion::default();
        let mut extra = [[0.0_f32; 4]; SHADER_EXTRA_COLUMNS];
        extra[0] = [1.0, 9.0, 0.0, 0.0];
        extra[3] = [100.0, 20.0, 26.0, 7.0];
        let params = ShaderParams16::from_columns([
            [0.22, 1.0, 18.0, 760.0],
            [148.0, 1.5, 18.0, 26.0],
            [0.0; 4],
            [1.35, 0.45, 0.90, 0.85],
        ])
        .with_extra(extra);

        let first = advance_droplets(&mut motion, &params, now, true);
        let later = advance_droplets(&mut motion, &params, now + Duration::from_millis(16), true);
        assert_eq!(first.columns, params.columns);
        assert_eq!(later.columns, params.columns);
        assert_ne!(later.extra()[3][0], params.extra()[3][0]);
        assert!(later.extra()[3][3] > 0.0);
    }
}

#[cfg(test)]
mod glass_spring_tests {
    use super::*;

    #[test]
    fn retarget_preserves_the_presented_position_and_velocity() {
        let start = Instant::now();
        let mut spring = GlassSpring::default();
        assert_eq!(spring.sample(0.0, start, false), 0.0);
        spring.sample(1.0, start, true);
        let mid = start + Duration::from_millis(55);
        let position = spring.sample(1.0, mid, true);
        let velocity = spring.velocity;
        assert!(position > 0.25 && position < 0.9);
        assert!(velocity > 0.0);
        assert!((spring.sample(0.0, mid, true) - position).abs() < 1e-5);
        assert!((spring.velocity - velocity).abs() < 1e-5);
        assert_eq!(
            spring.sample(0.0, mid + Duration::from_millis(520), false),
            0.0
        );
    }
}
