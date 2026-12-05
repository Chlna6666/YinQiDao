//! GPU producer for the sampleable glass path; never reads the desktop.
use std::sync::Arc;

use gfx_core::{
    BindGroupId, BlendMode, BufferId, ClearColor, ColorAttachmentDescriptor, ColorTargetState,
    DrawCommand, Extent2d, Format, LoadOp, MemoryLocation, PipelineLayoutId, PrimitiveTopology,
    RasterState, RenderCommand, RenderPassDescriptor, RenderPassId, RenderPipelineDescriptor,
    RenderPipelineId, SamplerId, ShaderModuleDescriptor, ShaderModuleId, ShaderStage,
    TextureDescriptor, TextureDimension, TextureId, TextureUsage, TextureViewDescriptor,
    TextureViewId, bind_group_list,
};
use gpui::{ExtensionDevice, RendererExtensionContext, RendererExtensionPass};

use super::shader_effect::{create_effect_bind_group, embedded_shader};

const FORMAT: Format = Format::Rgba16Float;

pub(super) struct GlassPreblur {
    pub source: TextureViewId,
    pub accepted_key: Option<(u64, u32)>,
    render_pass: Option<RenderPassId>,
    vertex: Option<ShaderModuleId>,
    fragment: Option<ShaderModuleId>,
    pipeline: Option<RenderPipelineId>,
    texture: Option<TextureId>,
    view: Option<TextureViewId>,
    consumer: Option<BindGroupId>,
}

impl GlassPreblur {
    pub fn new(
        device: &mut dyn ExtensionDevice,
        context: &RendererExtensionContext,
        source: TextureViewId,
        width: u32,
        height: u32,
        layout: gfx_core::BindGroupLayoutId,
        pipeline_layout: PipelineLayoutId,
        buffer: BufferId,
        sampler: SamplerId,
    ) -> gpui::Result<Self> {
        let mut output = Self {
            source,
            accepted_key: None,
            render_pass: None,
            vertex: None,
            fragment: None,
            pipeline: None,
            texture: None,
            view: None,
            consumer: None,
        };
        let result = (|| -> gpui::Result<()> {
            let extent = Extent2d::new(width.div_ceil(2), height.div_ceil(2))?;
            let pass = device.create_render_pass(&RenderPassDescriptor {
                label: Some("Liquid glass half-resolution FP16 backdrop".into()),
                color_attachments: vec![ColorAttachmentDescriptor { format: FORMAT }],
                depth_attachment: None,
                sample_count: 1,
                resolve_target: None,
            })?;
            output.render_pass = Some(pass);
            let texture = device.create_texture(&TextureDescriptor {
                label: Some("Liquid glass half-resolution FP16 image".into()),
                size: extent,
                format: FORMAT,
                memory_location: MemoryLocation::GpuOnly,
                usage: TextureUsage::SAMPLED | TextureUsage::COLOR_ATTACHMENT,
                mip_level_count: 1,
                dimension: TextureDimension::D2,
                sample_count: 1,
            })?;
            output.texture = Some(texture);
            let view = device.create_texture_view(&TextureViewDescriptor {
                label: Some("Liquid glass half-resolution FP16 view".into()),
                texture,
                format: FORMAT,
                base_mip_level: 0,
                mip_level_count: 1,
            })?;
            output.view = Some(view);
            let (vs, fs) = ("vs_glass_preblur", "fs_glass_preblur");
            let vertex = device.create_shader_module(&ShaderModuleDescriptor {
                label: Some(vs.into()),
                binary: embedded_shader(context.backend_kind(), ShaderStage::Vertex, vs)?,
            })?;
            output.vertex = Some(vertex);
            let fragment = device.create_shader_module(&ShaderModuleDescriptor {
                label: Some(fs.into()),
                binary: embedded_shader(context.backend_kind(), ShaderStage::Fragment, fs)?,
            })?;
            output.fragment = Some(fragment);
            output.pipeline = Some(device.create_render_pipeline(
                &RenderPipelineDescriptor {
                    label: Some("Liquid glass GPU preblur".into()),
                    vertex_shader: vertex,
                    vertex_entry_point: vs.into(),
                    fragment_shader: fragment,
                    fragment_entry_point: fs.into(),
                    vertex_buffers: Vec::new(),
                    render_pass: pass,
                    pipeline_layout: Some(pipeline_layout),
                    color_targets: vec![ColorTargetState::new(FORMAT, BlendMode::Replace)],
                    primitive_topology: PrimitiveTopology::TriangleList,
                    raster: RasterState {
                        front_face: gfx_core::FrontFace::Ccw,
                        cull_mode: None,
                    },
                    depth_state: None,
                },
                extent,
            )?);
            output.consumer = Some(create_effect_bind_group(
                device, layout, buffer, view, sampler,
            )?);
            Ok(())
        })();
        match result {
            Ok(()) => Ok(output),
            Err(error) => {
                output.destroy(device);
                Err(error)
            }
        }
    }

    pub fn plan(&self, source: BindGroupId) -> RendererExtensionPass {
        RendererExtensionPass {
            target: self.view.expect("preblur view"),
            color_attachments: Arc::default(),
            resolve_target: None,
            render_pass: self.render_pass.expect("preblur pass"),
            commands: Arc::from([RenderCommand::Draw(DrawCommand {
                pipeline: self.pipeline.expect("preblur pipeline"),
                bind_groups: bind_group_list([source]),
                vertex_count: 3,
                first_vertex: 0,
                instance_count: 1,
                first_instance: 0,
                scissor: None,
            })]),
            run_plan: None,
            sampled_table: None,
            gpu_work_tag: None,
            color_load_op: LoadOp::Clear(ClearColor::default()),
            depth_attachment: None,
        }
    }

    pub fn consumer(&self) -> BindGroupId {
        self.consumer.expect("preblur consumer")
    }

    pub fn destroy(self, device: &mut dyn ExtensionDevice) {
        if let Some(resource) = self.consumer {
            let _ = device.destroy_bind_group(resource);
        }
        if let Some(resource) = self.pipeline {
            let _ = device.destroy_render_pipeline(resource);
        }
        if let Some(resource) = self.fragment {
            let _ = device.destroy_shader_module(resource);
        }
        if let Some(resource) = self.vertex {
            let _ = device.destroy_shader_module(resource);
        }
        if let Some(resource) = self.view {
            let _ = device.destroy_texture_view(resource);
        }
        if let Some(resource) = self.texture {
            let _ = device.destroy_texture(resource);
        }
        if let Some(resource) = self.render_pass {
            let _ = device.destroy_render_pass(resource);
        }
    }
}
