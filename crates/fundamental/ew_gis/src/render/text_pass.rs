//! Label pass: one instanced draw for every screen-space quad.
//!
//! Glyphs, label plates and leader lines share one R8 atlas and one pipeline,
//! so a frame with hundreds of labels still costs a single draw call. Instances
//! are rebuilt on the CPU each frame (the label layout depends on the camera),
//! which keeps the renderer free of any text state between frames.

use bytemuck::cast_slice;

use crate::gpu::GpuContext;
use crate::gpu::pipelines::{
    ScreenUniform, TextInstance, create_text_pipeline, make_pipeline_layout, text_bind_group_layout,
};
use crate::text::ATLAS_SIZE;

const INITIAL_INSTANCES: u64 = 4096;

pub struct TextPass {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    screen_uniform: wgpu::Buffer,
    atlas: wgpu::Texture,
    instances: wgpu::Buffer,
    instance_capacity: usize,
    count: usize,
    screen: [f32; 2],
}

impl TextPass {
    pub fn new(gpu: &GpuContext, format: wgpu::TextureFormat) -> Self {
        let layout = text_bind_group_layout(&gpu.device);
        let pipeline_layout = make_pipeline_layout(&gpu.device, "ew_gis text", &layout);
        let pipeline = create_text_pipeline(&gpu.device, format, &pipeline_layout);

        let screen_uniform = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ew_gis text screen"),
            size: std::mem::size_of::<ScreenUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let atlas = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ew_gis label atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_SIZE,
                height: ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let atlas_view = atlas.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ew_gis label sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ew_gis text bind group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: screen_uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&atlas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let instances = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ew_gis text instances"),
            size: INITIAL_INSTANCES * std::mem::size_of::<TextInstance>() as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            pipeline,
            bind_group,
            screen_uniform,
            atlas,
            instances,
            instance_capacity: INITIAL_INSTANCES as usize,
            count: 0,
            screen: [1.0, 1.0],
        }
    }

    pub fn set_screen(&mut self, gpu: &GpuContext, width: f32, height: f32) {
        if self.screen == [width, height] {
            return;
        }
        self.screen = [width, height];
        gpu.queue.write_buffer(
            &self.screen_uniform,
            0,
            cast_slice(&[ScreenUniform::new(width, height)]),
        );
    }

    /// Upload the R8 atlas (already laid out by [`crate::text::TextEngine`]).
    pub fn upload_atlas(&self, gpu: &GpuContext, data: &[u8]) {
        if data.len() != (ATLAS_SIZE * ATLAS_SIZE * 4) as usize {
            log::warn!(
                "label atlas size {} does not match {}x{}; skipping upload",
                data.len(),
                ATLAS_SIZE,
                ATLAS_SIZE
            );
            return;
        }
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.atlas,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ATLAS_SIZE * 4),
                rows_per_image: Some(ATLAS_SIZE),
            },
            wgpu::Extent3d {
                width: ATLAS_SIZE,
                height: ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Replace the instance list for this frame.
    pub fn upload(&mut self, gpu: &GpuContext, instances: &[TextInstance]) {
        if instances.len() > self.instance_capacity {
            let capacity = instances
                .len()
                .next_power_of_two()
                .max(INITIAL_INSTANCES as usize);
            self.instances = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ew_gis text instances"),
                size: capacity as u64 * std::mem::size_of::<TextInstance>() as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.instance_capacity = capacity;
        }
        if !instances.is_empty() {
            gpu.queue
                .write_buffer(&self.instances, 0, cast_slice(instances));
        }
        self.count = instances.len();
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if self.count == 0 {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.draw(0..6, 0..self.count as u32);
    }
}
