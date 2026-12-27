use crate::dmabuf_egl::NUM_SLOTS;
use crate::video::VideoShared;
use crate::vulkan_import::import_dmabuf_texture;
use iced::{ContentFit, Rectangle, Size};
use iced_wgpu::graphics::Viewport;
use iced_wgpu::primitive::{Pipeline, Primitive};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

const WGSL_SHADER: &str = include_str!("shader.wgsl");

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct QuadUniforms {
    uv_scale: [f32; 2],
    has_frame: u32,
    _pad: u32,
}

struct ImportedSlot {
    generation: u64,
    _texture: wgpu::Texture,
    _view: wgpu::TextureView,
    bind_group: Arc<wgpu::BindGroup>,
}

struct SwUploadedTexture {
    width: u32,
    height: u32,
    frame_seq: u64,
    texture: wgpu::Texture,
    _view: wgpu::TextureView,
    bind_group: Arc<wgpu::BindGroup>,
}

struct VideoGpuCache {
    weak: Weak<VideoShared>,
    dmabuf_slots: [Option<ImportedSlot>; NUM_SLOTS],
    sw_tex: Option<SwUploadedTexture>,
}

struct PreparedDraw {
    tex_bind_group: Arc<wgpu::BindGroup>,
    uniform_bind_group: wgpu::BindGroup,
}

pub struct VideoPipeline {
    render_pipeline: wgpu::RenderPipeline,
    tex_bgl: wgpu::BindGroupLayout,
    uniform_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    fallback_black_bg: Arc<wgpu::BindGroup>,
    srgb_target: bool,
    videos: HashMap<u64, VideoGpuCache>,
    prepared: HashMap<u64, PreparedDraw>,
}

impl Pipeline for VideoPipeline {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
    ) -> Self {
        // Match `iced 0.14`'s `web-colors` / sRGB surface configuration so `libmpv`'s
        // gamma-encoded sRGB output never undergoes double or missing gamma conversion.
        let srgb_target = format.is_srgb();

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("iced-mpv-quad-shader"),
            source: wgpu::ShaderSource::Wgsl(WGSL_SHADER.into()),
        });

        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("iced-mpv-tex-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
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

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("iced-mpv-uniform-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("iced-mpv-pipeline-layout"),
            bind_group_layouts: &[&tex_bgl, &uniform_bgl],
            push_constant_ranges: &[],
        });

        let render_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("iced-mpv-render-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("iced-mpv-linear-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let tex_fmt = if srgb_target {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("iced-mpv-dummy-black"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: tex_fmt,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &dummy_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[0, 0, 0, 255],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let dummy_view = dummy_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let fallback_black_bg = Arc::new(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("iced-mpv-dummy-bg"),
            layout: &tex_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&dummy_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        }));

        Self {
            render_pipeline,
            tex_bgl,
            uniform_bgl,
            sampler,
            fallback_black_bg,
            srgb_target,
            videos: HashMap::new(),
            prepared: HashMap::new(),
        }
    }

    fn trim(&mut self) {
        self.prepared.clear();
        self.videos
            .retain(|_, entry| entry.weak.strong_count() > 0);
    }
}

pub(crate) fn compute_uv_scale(
    content_fit: ContentFit,
    video_size: (u32, u32),
    bounds_size: Size,
) -> [f32; 2] {
    let (vw, vh) = video_size;
    if vw == 0 || vh == 0 || bounds_size.width <= 0.0 || bounds_size.height <= 0.0 {
        return [1.0, 1.0];
    }
    let content = Size::new(vw as f32, vh as f32);
    let fitted = content_fit.fit(content, bounds_size);
    let sx = (fitted.width / bounds_size.width).max(1e-6);
    let sy = (fitted.height / bounds_size.height).max(1e-6);
    [sx, sy]
}

#[derive(Debug)]
pub struct VideoPrimitive {
    instance_id: u64,
    shared: Arc<VideoShared>,
    content_fit: ContentFit,
}

impl VideoPrimitive {
    pub(crate) fn new(shared: Arc<VideoShared>, content_fit: ContentFit) -> Self {
        Self {
            instance_id: NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            shared,
            content_fit,
        }
    }
}

impl Primitive for VideoPrimitive {
    type Pipeline = VideoPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        _viewport: &Viewport,
    ) {
        let cache = pipeline
            .videos
            .entry(self.shared.id)
            .or_insert_with(|| VideoGpuCache {
                weak: Arc::downgrade(&self.shared),
                dmabuf_slots: [const { None }; NUM_SLOTS],
                sw_tex: None,
            });

        let mut active_bg: Option<Arc<wgpu::BindGroup>> = None;
        let mut frame_dims: Option<(u32, u32)> = None;

        // 1. Zero-copy DMA-BUF -> Vulkan `VkImage` -> `wgpu::Texture` path.
        if self.shared.zero_copy.load(Ordering::Acquire) {
            let published = self.shared.gpu_frame.lock().clone();
            if let Some(gpu_frame) = published {
                let slot_idx = gpu_frame.slot_index % NUM_SLOTS;
                self.shared.in_use_slot.store(slot_idx, Ordering::Release);

                let needs_import = cache.dmabuf_slots[slot_idx]
                    .as_ref()
                    .is_none_or(|s| s.generation != gpu_frame.generation);

                if needs_import {
                    match import_dmabuf_texture(device, &gpu_frame, pipeline.srgb_target) {
                        Ok(tex) => {
                            let view =
                                tex.create_view(&wgpu::TextureViewDescriptor::default());
                            let bg = Arc::new(device.create_bind_group(
                                &wgpu::BindGroupDescriptor {
                                    label: Some("iced-mpv-dmabuf-bg"),
                                    layout: &pipeline.tex_bgl,
                                    entries: &[
                                        wgpu::BindGroupEntry {
                                            binding: 0,
                                            resource: wgpu::BindingResource::TextureView(&view),
                                        },
                                        wgpu::BindGroupEntry {
                                            binding: 1,
                                            resource: wgpu::BindingResource::Sampler(
                                                &pipeline.sampler,
                                            ),
                                        },
                                    ],
                                },
                            ));
                            cache.dmabuf_slots[slot_idx] = Some(ImportedSlot {
                                generation: gpu_frame.generation,
                                _texture: tex,
                                _view: view,
                                bind_group: bg,
                            });
                        }
                        Err(_) => {
                            // Runtime fallback if `wgpu` is not running on a DMA-BUF-capable
                            // Vulkan device: switch cleanly to CPU readback + `write_texture`.
                            self.shared.zero_copy.store(false, Ordering::Release);
                            self.shared.need_cpu_readback.store(true, Ordering::Release);
                            self.shared.signal_worker(true, false);
                        }
                    }
                }

                if let Some(slot) = cache.dmabuf_slots[slot_idx].as_ref() {
                    active_bg = Some(Arc::clone(&slot.bind_group));
                    frame_dims = Some((gpu_frame.width, gpu_frame.height));
                }
            }
        }

        // 2. Software / readback fallback (`queue.write_texture`) ONLY when zero-copy is inactive.
        if active_bg.is_none() && !self.shared.zero_copy.load(Ordering::Acquire) {
            let sw = self.shared.sw_frame.lock().clone();
            if let Some(sw_frame) = sw {
                let recreate = cache.sw_tex.as_ref().is_none_or(|t| {
                    t.width != sw_frame.width || t.height != sw_frame.height
                });

                if recreate {
                    let tex_fmt = if pipeline.srgb_target {
                        wgpu::TextureFormat::Rgba8UnormSrgb
                    } else {
                        wgpu::TextureFormat::Rgba8Unorm
                    };
                    let tex = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("iced-mpv-sw-fallback"),
                        size: wgpu::Extent3d {
                            width: sw_frame.width,
                            height: sw_frame.height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: tex_fmt,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING
                            | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                    let bg = Arc::new(device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("iced-mpv-sw-bg"),
                        layout: &pipeline.tex_bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(&view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::Sampler(&pipeline.sampler),
                            },
                        ],
                    }));
                    cache.sw_tex = Some(SwUploadedTexture {
                        width: sw_frame.width,
                        height: sw_frame.height,
                        frame_seq: 0,
                        texture: tex,
                        _view: view,
                        bind_group: bg,
                    });
                }

                if let Some(sw_tex) = cache.sw_tex.as_mut() {
                    if sw_tex.frame_seq != sw_frame.frame_seq {
                        queue.write_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &sw_tex.texture,
                                mip_level: 0,
                                origin: wgpu::Origin3d::ZERO,
                                aspect: wgpu::TextureAspect::All,
                            },
                            &sw_frame.rgba,
                            wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(sw_frame.width * 4),
                                rows_per_image: Some(sw_frame.height),
                            },
                            wgpu::Extent3d {
                                width: sw_frame.width,
                                height: sw_frame.height,
                                depth_or_array_layers: 1,
                            },
                        );
                        sw_tex.frame_seq = sw_frame.frame_seq;
                    }
                    active_bg = Some(Arc::clone(&sw_tex.bind_group));
                    frame_dims = Some((sw_frame.width, sw_frame.height));
                }
            }
        }

        let video_size = {
            let vw = self.shared.video_w.load(Ordering::Acquire);
            let vh = self.shared.video_h.load(Ordering::Acquire);
            if vw > 0 && vh > 0 {
                (vw, vh)
            } else {
                frame_dims.unwrap_or((0, 0))
            }
        };

        let has_frame = u32::from(active_bg.is_some() && video_size.0 > 0 && video_size.1 > 0);
        let uv_scale = compute_uv_scale(self.content_fit, video_size, bounds.size());
        let uniforms = QuadUniforms {
            uv_scale,
            has_frame,
            _pad: 0,
        };

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("iced-mpv-quad-uniform"),
            size: std::mem::size_of::<QuadUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&uniform_buf, 0, bytemuck::bytes_of(&uniforms));

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("iced-mpv-uniform-bg"),
            layout: &pipeline.uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });

        pipeline.prepared.insert(
            self.instance_id,
            PreparedDraw {
                tex_bind_group: active_bg
                    .unwrap_or_else(|| Arc::clone(&pipeline.fallback_black_bg)),
                uniform_bind_group,
            },
        );
    }

    fn draw(
        &self,
        pipeline: &Self::Pipeline,
        render_pass: &mut wgpu::RenderPass<'_>,
    ) -> bool {
        let Some(prep) = pipeline.prepared.get(&self.instance_id) else {
            return false;
        };
        render_pass.set_pipeline(&pipeline.render_pipeline);
        render_pass.set_bind_group(0, prep.tex_bind_group.as_ref(), &[]);
        render_pass.set_bind_group(1, &prep.uniform_bind_group, &[]);
        render_pass.draw(0..4, 0..1);
        true
    }
}
