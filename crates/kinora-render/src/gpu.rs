use crate::scene::{Scene, Tex};
use crate::Image;
use anyhow::{anyhow, Result};
use std::collections::HashMap;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniform {
    out_size: [f32; 2],
    kind: u32,
    samples: u32,
    quad: [f32; 4],
    rect: [f32; 4],
    prm: [f32; 4],
    c1: [f32; 4],
    c2: [f32; 4],
    view: [f32; 4],
    pview: [f32; 4],
    crop: [f32; 4],
    vel: [f32; 4],
}

const UNIFORM_STRIDE: u64 = 256;
const MAX_LAYERS: u64 = 64;

struct TexEntry {
    tex: wgpu::Texture,
    bind: wgpu::BindGroup,
    w: u32,
    h: u32,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    ubuf: wgpu::Buffer,
    ubind: wgpu::BindGroup,
    tex_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    white: TexEntry,
    screen: Option<TexEntry>,
    camera: Option<TexEntry>,
    images: HashMap<String, TexEntry>,
    target: Option<(wgpu::Texture, wgpu::Buffer, u32, u32)>,
    pub adapter_name: String,
}

impl Renderer {
    pub fn new() -> Result<Self> {
        pollster::block_on(Self::new_async())
    }

    async fn new_async() -> Result<Self> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor { backends: wgpu::Backends::PRIMARY, ..Default::default() });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
            })
            .await
            .map_err(|e| anyhow!("no GPU adapter: {e}"))?;
        let adapter_name = adapter.get_info().name;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("kinora"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            })
            .await?;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kinora-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let ulayout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Uniform>() as u64),
                },
                count: None,
            }],
        });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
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
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[&ulayout, &tex_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kinora-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });
        let ubuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniforms"),
            size: UNIFORM_STRIDE * MAX_LAYERS,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ubind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &ulayout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &ubuf,
                    offset: 0,
                    size: wgpu::BufferSize::new(std::mem::size_of::<Uniform>() as u64),
                }),
            }],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: None,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let mut r = Self {
            white: Self::make_tex(&device, &tex_layout, &sampler, 1, 1),
            device,
            queue,
            pipeline,
            ubuf,
            ubind,
            tex_layout,
            sampler,
            screen: None,
            camera: None,
            images: HashMap::new(),
            target: None,
            adapter_name,
        };
        let white = [255u8; 4];
        Self::upload(&r.queue, &r.white, &white);
        r.white.w = 1;
        Ok(r)
    }

    fn make_tex(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, sampler: &wgpu::Sampler, w: u32, h: u32) -> TexEntry {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
            ],
        });
        TexEntry { tex, bind, w, h }
    }

    fn upload(queue: &wgpu::Queue, t: &TexEntry, rgba: &[u8]) {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &t.tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * t.w), rows_per_image: Some(t.h) },
            wgpu::Extent3d { width: t.w, height: t.h, depth_or_array_layers: 1 },
        );
    }

    fn ensure(slot: &mut Option<TexEntry>, device: &wgpu::Device, layout: &wgpu::BindGroupLayout, sampler: &wgpu::Sampler, w: u32, h: u32) {
        if slot.as_ref().map(|t| t.w != w || t.h != h).unwrap_or(true) {
            *slot = Some(Self::make_tex(device, layout, sampler, w, h));
        }
    }

    pub fn set_screen(&mut self, img: &Image) {
        Self::ensure(&mut self.screen, &self.device, &self.tex_layout, &self.sampler, img.width, img.height);
        Self::upload(&self.queue, self.screen.as_ref().unwrap(), &img.rgba);
    }

    pub fn set_camera(&mut self, img: &Image) {
        Self::ensure(&mut self.camera, &self.device, &self.tex_layout, &self.sampler, img.width, img.height);
        Self::upload(&self.queue, self.camera.as_ref().unwrap(), &img.rgba);
    }

    /// Render a scene and read it back as RGBA8.
    pub fn render(&mut self, scene: &Scene) -> Result<Vec<u8>> {
        let (w, h) = (scene.width, scene.height);
        if self.target.as_ref().map(|t| t.2 != w || t.3 != h).unwrap_or(true) {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("target"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let bpr = (w * 4).div_ceil(256) * 256;
            let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback"),
                size: (bpr * h) as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.target = Some((tex, buf, w, h));
        }

        // upload image textures used by this scene
        for l in &scene.layers {
            if let Tex::Image(key, img) = &l.tex {
                let stale = self.images.get(key).map(|t| t.w != img.width || t.h != img.height).unwrap_or(true);
                if stale {
                    let t = Self::make_tex(&self.device, &self.tex_layout, &self.sampler, img.width, img.height);
                    Self::upload(&self.queue, &t, &img.rgba);
                    self.images.insert(key.clone(), t);
                }
            }
        }
        if self.images.len() > 256 {
            self.images.retain(|k, _| k.starts_with("cur:") || k.starts_with("vec:"));
        }

        let n = scene.layers.len().min(MAX_LAYERS as usize);
        let mut data = vec![0u8; UNIFORM_STRIDE as usize * n];
        for (i, l) in scene.layers.iter().take(n).enumerate() {
            let u = Uniform {
                out_size: [w as f32, h as f32],
                kind: l.kind,
                samples: l.samples,
                quad: l.quad,
                rect: l.rect,
                prm: l.prm,
                c1: l.c1,
                c2: l.c2,
                view: l.view,
                pview: l.pview,
                crop: l.crop,
                vel: l.vel,
            };
            let b = bytemuck::bytes_of(&u);
            data[i * UNIFORM_STRIDE as usize..i * UNIFORM_STRIDE as usize + b.len()].copy_from_slice(b);
        }
        if n > 0 {
            self.queue.write_buffer(&self.ubuf, 0, &data);
        }

        let (tex, buf, _, _) = self.target.as_ref().unwrap();
        let view = tex.create_view(&Default::default());
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            for (i, l) in scene.layers.iter().take(n).enumerate() {
                let tb = match &l.tex {
                    Tex::None => &self.white.bind,
                    Tex::Screen => match &self.screen {
                        Some(t) => &t.bind,
                        None => continue,
                    },
                    Tex::Camera => match &self.camera {
                        Some(t) => &t.bind,
                        None => continue,
                    },
                    Tex::Image(k, _) => match self.images.get(k) {
                        Some(t) => &t.bind,
                        None => continue,
                    },
                };
                pass.set_bind_group(0, &self.ubind, &[(i as u64 * UNIFORM_STRIDE) as u32]);
                pass.set_bind_group(1, tb, &[]);
                pass.draw(0..6, 0..1);
            }
        }
        let bpr = (w * 4).div_ceil(256) * 256;
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo {
                buffer: buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit(Some(enc.finish()));
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = self.device.poll(wgpu::PollType::Wait);
        rx.recv()??;
        let mut out = vec![0u8; (w * h * 4) as usize];
        {
            let mapped = slice.get_mapped_range();
            for y in 0..h as usize {
                let s = y * bpr as usize;
                out[y * w as usize * 4..(y + 1) * w as usize * 4].copy_from_slice(&mapped[s..s + w as usize * 4]);
            }
        }
        buf.unmap();
        Ok(out)
    }
}
