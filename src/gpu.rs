//! GPU renderer (wgpu).
//!
//! Per frame:
//! 1. the pre-rendered background is copied into an *albedo* texture and the
//!    opaque circles are rasterised on top of it (antialiased in the shader),
//! 2. a fullscreen pass ray traces the lighting over that albedo,
//! 3. the emissive light bodies and the FPS panel are drawn on top.
//!
//! [`Renderer`] only needs a device and a target view, so it is used both by
//! the window ([`Gpu`]) and by the headless tests.

use crate::light;
use crate::physics::Circle;
use bytemuck::{Pod, Zeroable};
use std::sync::Arc;

/// Size of the overlay (menu / FPS panel) texture in output pixels.
pub const OVERLAY_W: usize = 2048;
pub const OVERLAY_H: usize = 2048;
/// The overlay texture holds two slots, one above the other: the menu / FPS panel in
/// rows `0..OVERLAY_SLOT_H` and the controls bar in the rows below.
pub const OVERLAY_SLOT_H: usize = OVERLAY_H / 2;

const INITIAL_CAPACITY: usize = 256;
const ALBEDO_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Highest HDR headroom (times SDR white) the renderer will use, however bright the display.
const MAX_HEADROOM: f32 = 4.0;
/// How often (in frames) the display's current HDR headroom is re-read.
const HEADROOM_POLL_FRAMES: u32 = 30;

/// One circle as the shader sees it.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuCircle {
    x: f32,
    y: f32,
    r: f32,
    color: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    size: [f32; 2],
    ambient: f32,
    scale_factor: f32,
    flags: u32,
    n_blockers: u32,
    n_lights: u32,
    _pad: u32,
    overlay: [f32; 4],
    bar: [f32; 4],
    out_size: [f32; 2],
    /// HDR: how many times SDR white the display can show (1.0 = SDR).
    headroom: f32,
    _pad2: f32,
}

/// A pre-drawn panel (0x00RRGGBB pixels, `stride` per row). It is drawn at native
/// output resolution, so the render scale never affects it.
pub struct Overlay<'a> {
    pub pixels: &'a [u32],
    pub stride: usize,
    /// (x, y, width, height) of the part of `pixels` to show.
    pub rect: (usize, usize, usize, usize),
    /// Top-left corner of that part on the output, in output pixels.
    pub dest: (usize, usize),
}

pub struct FrameInput<'a> {
    pub circles: &'a [Circle],
    pub ambient: f32,
    pub overlay: Option<Overlay<'a>>,
    pub scale_factor: f32,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    srgb_out: bool,
    /// Output is linear extended-range (scRGB, `Rgba16Float`): 1.0 = SDR white, values
    /// above it are HDR highlights.
    hdr: bool,
    headroom: f32,
    output_format: wgpu::TextureFormat,
    size: (u32, u32),
    output_size: (u32, u32),
    /// Where the scene is drawn on the output (x, y, w, h); `None` = the whole output.
    scene_rect: Option<(u32, u32, u32, u32)>,
    /// Controls bar on the output (x, y, w, h); zero width = none.
    bar_rect: [f32; 4],

    base_tex: wgpu::Texture,
    albedo_tex: wgpu::Texture,
    scene_output_tex: wgpu::Texture,
    overlay_tex: wgpu::Texture,
    params_buf: wgpu::Buffer,
    circle_buf: wgpu::Buffer,
    capacity: usize,

    layout0: wgpu::BindGroupLayout,
    layout1: wgpu::BindGroupLayout,
    present_layout: wgpu::BindGroupLayout,
    present_sampler: wgpu::Sampler,
    group0: wgpu::BindGroup,
    group1: wgpu::BindGroup,
    present_group: wgpu::BindGroup,

    albedo_pipeline: wgpu::RenderPipeline,
    light_pipeline: wgpu::RenderPipeline,
    body_pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
    present_pipeline: wgpu::RenderPipeline,

    circles: Vec<GpuCircle>,
    rgba: Vec<u8>,
}

impl Renderer {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        out_format: wgpu::TextureFormat,
        w: u32,
        h: u32,
    ) -> Self {
        let (device, queue) = (device.clone(), queue.clone());
        let source = format!(
            "{}\n{}",
            light::wgsl_constants(),
            include_str!("shader.wgsl")
        );
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("boiby shader"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });

        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let texture = || wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let frag = wgpu::ShaderStages::FRAGMENT;
        let layout0 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("params + circles"),
            entries: &[
                entry(0, both, buffer(wgpu::BufferBindingType::Uniform)),
                entry(
                    1,
                    frag,
                    buffer(wgpu::BufferBindingType::Storage { read_only: true }),
                ),
            ],
        });
        let layout1 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("albedo + overlay"),
            entries: &[entry(0, frag, texture()), entry(1, frag, texture())],
        });
        let present_texture = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let present_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rendered scene"),
            entries: &[
                entry(0, frag, present_texture),
                entry(
                    1,
                    frag,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
            ],
        });
        let layout_circles = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("circles"),
            bind_group_layouts: &[Some(&layout0)],
            immediate_size: 0,
        });
        let layout_full = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fullscreen"),
            bind_group_layouts: &[Some(&layout0), Some(&layout1)],
            immediate_size: 0,
        });
        let layout_present = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("present"),
            bind_group_layouts: &[Some(&layout0), Some(&layout1), Some(&present_layout)],
            immediate_size: 0,
        });

        let instance_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<GpuCircle>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &[
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x3,
                    offset: 0,
                    shader_location: 0,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Uint32,
                    offset: 12,
                    shader_location: 1,
                },
            ],
        };
        let alpha_blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let make = |label: &str,
                    layout: &wgpu::PipelineLayout,
                    vs: &str,
                    fs: &str,
                    format: wgpu::TextureFormat,
                    blend: Option<wgpu::BlendState>,
                    instanced: bool| {
            let layouts = [Some(instance_layout.clone())];
            let buffers: &[Option<wgpu::VertexBufferLayout>] =
                if instanced { &layouts } else { &[] };
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(vs),
                    compilation_options: Default::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let albedo_pipeline = make(
            "albedo circles",
            &layout_circles,
            "vs_circle",
            "fs_circle_albedo",
            ALBEDO_FORMAT,
            Some(alpha_blend),
            true,
        );
        let light_pipeline = make(
            "lighting",
            &layout_full,
            "vs_full",
            "fs_light",
            out_format,
            None,
            false,
        );
        let body_pipeline = make(
            "light bodies",
            &layout_circles,
            "vs_circle",
            "fs_circle_out",
            out_format,
            Some(alpha_blend),
            true,
        );
        let overlay_pipeline = make(
            "fps panel",
            &layout_full,
            "vs_overlay",
            "fs_overlay",
            out_format,
            None,
            false,
        );
        let present_pipeline = make(
            "present",
            &layout_present,
            "vs_present",
            "fs_present",
            out_format,
            None,
            false,
        );

        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("params"),
            size: std::mem::size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let circle_buf = Self::create_circle_buffer(&device, INITIAL_CAPACITY);
        let overlay_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fps panel"),
            size: wgpu::Extent3d {
                width: OVERLAY_W as u32,
                height: OVERLAY_H as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: ALBEDO_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let present_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("render scale sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let (base_tex, albedo_tex) = Self::create_scene_textures(&device, w.max(1), h.max(1));
        let scene_output_tex = Self::create_output_texture(&device, out_format, w.max(1), h.max(1));
        let group0 = Self::make_group0(&device, &layout0, &params_buf, &circle_buf);
        let group1 = Self::make_group1(&device, &layout1, &albedo_tex, &overlay_tex);
        let present_group = Self::make_present_group(
            &device,
            &present_layout,
            &scene_output_tex,
            &present_sampler,
        );

        Self {
            device,
            queue,
            srgb_out: out_format.has_srgb_suffix(),
            hdr: false,
            headroom: 1.0,
            output_format: out_format,
            size: (w.max(1), h.max(1)),
            output_size: (w.max(1), h.max(1)),
            scene_rect: None,
            bar_rect: [0.0; 4],
            base_tex,
            albedo_tex,
            scene_output_tex,
            overlay_tex,
            params_buf,
            circle_buf,
            capacity: INITIAL_CAPACITY,
            layout0,
            layout1,
            present_layout,
            present_sampler,
            group0,
            group1,
            present_group,
            albedo_pipeline,
            light_pipeline,
            body_pipeline,
            overlay_pipeline,
            present_pipeline,
            circles: Vec::new(),
            rgba: Vec::new(),
        }
    }

    fn create_circle_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("circles"),
            size: (capacity * std::mem::size_of::<GpuCircle>()) as u64,
            usage: wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn create_scene_textures(
        device: &wgpu::Device,
        w: u32,
        h: u32,
    ) -> (wgpu::Texture, wgpu::Texture) {
        let make = |label, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: ALBEDO_FORMAT,
                usage,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        };
        (
            make(
                "background",
                wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            ),
            make(
                "albedo",
                wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_DST,
            ),
        )
    }

    fn create_output_texture(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        w: u32,
        h: u32,
    ) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scaled scene output"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    }

    fn make_group0(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        params: &wgpu::Buffer,
        circles: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("params + circles"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: circles.as_entire_binding(),
                },
            ],
        })
    }

    fn make_group1(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        albedo: &wgpu::Texture,
        overlay: &wgpu::Texture,
    ) -> wgpu::BindGroup {
        let albedo = albedo.create_view(&Default::default());
        let overlay = overlay.create_view(&Default::default());
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("albedo + overlay"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&albedo),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&overlay),
                },
            ],
        })
    }

    fn make_present_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        scene_output: &wgpu::Texture,
        sampler: &wgpu::Sampler,
    ) -> wgpu::BindGroup {
        let view = scene_output.create_view(&Default::default());
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scaled scene output"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        })
    }

    /// Switch the output to linear extended-range HDR (the target must be an `Rgba16Float`
    /// surface configured as `ExtendedSrgbLinear`).
    pub fn set_hdr(&mut self, enabled: bool) {
        self.hdr = enabled;
    }

    /// How many times SDR white the display can show right now; only used in HDR.
    pub fn set_headroom(&mut self, headroom: f32) {
        self.headroom = headroom.clamp(1.0, MAX_HEADROOM);
    }

    /// Size of the surface the overlay is drawn onto (defaults to the render size).
    pub fn set_output_size(&mut self, w: u32, h: u32) {
        self.output_size = (w.max(1), h.max(1));
    }

    /// Place the scene on the output; the rest of the output shows the bar background.
    pub fn set_scene_rect(&mut self, rect: Option<(u32, u32, u32, u32)>) {
        self.scene_rect = rect;
    }

    /// Upload the controls bar (`size.0` x `size.1` pixels, tightly packed) and show it
    /// with its top-left at `dest` on the output. It stays until replaced or cleared.
    pub fn set_bar(&mut self, pixels: &[u32], size: (usize, usize), dest: (usize, usize)) {
        let (w, h) = (size.0.min(OVERLAY_W), size.1.min(OVERLAY_SLOT_H));
        if w == 0 || h == 0 || pixels.len() < size.0 * h {
            self.bar_rect = [0.0; 4];
            return;
        }
        let mut rgba = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            for &p in &pixels[row * size.0..row * size.0 + w] {
                rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8, 255]);
            }
        }
        self.write_rgba(&self.overlay_tex, (0, OVERLAY_SLOT_H), (w, h), &rgba);
        self.bar_rect = [dest.0 as f32, dest.1 as f32, w as f32, h as f32];
    }

    pub fn clear_bar(&mut self) {
        self.bar_rect = [0.0; 4];
    }

    /// Resize the scene and upload the new pre-rendered background (0x00RRGGBB).
    pub fn resize(&mut self, w: u32, h: u32, background: &[u32]) {
        let (w, h) = (w.max(1), h.max(1));
        if (w, h) != self.size {
            let (base, albedo) = Self::create_scene_textures(&self.device, w, h);
            self.base_tex = base;
            self.albedo_tex = albedo;
            self.group1 = Self::make_group1(
                &self.device,
                &self.layout1,
                &self.albedo_tex,
                &self.overlay_tex,
            );
            self.scene_output_tex =
                Self::create_output_texture(&self.device, self.output_format, w, h);
            self.present_group = Self::make_present_group(
                &self.device,
                &self.present_layout,
                &self.scene_output_tex,
                &self.present_sampler,
            );
            self.size = (w, h);
        }
        self.upload_rgba(
            &self.base_tex,
            (0, 0),
            (w as usize, h as usize),
            background,
            w as usize,
        );
    }

    /// Convert rows of 0x00RRGGBB pixels to RGBA8 and write them into `texture`.
    fn upload_rgba(
        &self,
        texture: &wgpu::Texture,
        origin: (usize, usize),
        size: (usize, usize),
        pixels: &[u32],
        stride: usize,
    ) {
        let mut rgba = Vec::with_capacity(size.0 * size.1 * 4);
        for row in 0..size.1 {
            let start = (origin.1 + row) * stride + origin.0;
            for &p in &pixels[start..start + size.0] {
                rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8, 255]);
            }
        }
        self.write_rgba(texture, origin, size, &rgba);
    }

    fn write_rgba(
        &self,
        texture: &wgpu::Texture,
        origin: (usize, usize),
        size: (usize, usize),
        rgba: &[u8],
    ) {
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: origin.0 as u32,
                    y: origin.1 as u32,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.0 as u32 * 4),
                rows_per_image: Some(size.1 as u32),
            },
            wgpu::Extent3d {
                width: size.0 as u32,
                height: size.1 as u32,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Draw one frame into `target` (which must be in the format given to [`Renderer::new`]).
    pub fn render(&mut self, target: &wgpu::TextureView, frame: &FrameInput) {
        // Opaque circles first, then lights, in one buffer.
        self.circles.clear();
        let scale_factor = frame.scale_factor;
        let pack = |c: &Circle| GpuCircle {
            x: c.x * scale_factor,
            y: c.y * scale_factor,
            r: c.radius * scale_factor,
            color: c.color,
        };
        self.circles
            .extend(frame.circles.iter().filter(|c| !c.emissive).map(pack));
        let n_blockers = self.circles.len();
        self.circles
            .extend(frame.circles.iter().filter(|c| c.emissive).map(pack));
        let n_total = self.circles.len();

        if n_total > self.capacity {
            self.capacity = n_total.next_power_of_two();
            self.circle_buf = Self::create_circle_buffer(&self.device, self.capacity);
            self.group0 = Self::make_group0(
                &self.device,
                &self.layout0,
                &self.params_buf,
                &self.circle_buf,
            );
        }
        if n_total > 0 {
            self.queue
                .write_buffer(&self.circle_buf, 0, bytemuck::cast_slice(&self.circles));
        }

        let overlay_rect = match &frame.overlay {
            Some(o) => {
                let (x, y) = (o.rect.0, o.rect.1);
                let (w, h) = (o.rect.2.min(OVERLAY_W), o.rect.3.min(OVERLAY_SLOT_H));
                if w > 0 && h > 0 {
                    self.rgba.clear();
                    self.rgba.reserve(w * h * 4);
                    for row in 0..h {
                        let start = (y + row) * o.stride + x;
                        for &p in &o.pixels[start..start + w] {
                            self.rgba.extend_from_slice(&[
                                (p >> 16) as u8,
                                (p >> 8) as u8,
                                p as u8,
                                255,
                            ]);
                        }
                    }
                    let rgba = std::mem::take(&mut self.rgba);
                    self.write_rgba(&self.overlay_tex, (0, 0), (w, h), &rgba);
                    self.rgba = rgba;
                    [o.dest.0 as f32, o.dest.1 as f32, w as f32, h as f32]
                } else {
                    [0.0; 4]
                }
            }
            None => [0.0; 4],
        };

        let params = Params {
            size: [self.size.0 as f32, self.size.1 as f32],
            ambient: frame.ambient,
            scale_factor,
            flags: self.srgb_out as u32 | (self.hdr as u32) << 1,
            n_blockers: n_blockers as u32,
            n_lights: (n_total - n_blockers) as u32,
            _pad: 0,
            overlay: overlay_rect,
            bar: self.bar_rect,
            out_size: [self.output_size.0 as f32, self.output_size.1 as f32],
            headroom: if self.hdr { self.headroom } else { 1.0 },
            _pad2: 0.0,
        };
        self.queue
            .write_buffer(&self.params_buf, 0, bytemuck::bytes_of(&params));

        let stride = std::mem::size_of::<GpuCircle>() as u64;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });
        let extent = wgpu::Extent3d {
            width: self.size.0,
            height: self.size.1,
            depth_or_array_layers: 1,
        };
        encoder.copy_texture_to_texture(
            self.base_tex.as_image_copy(),
            self.albedo_tex.as_image_copy(),
            extent,
        );

        let albedo_view = self.albedo_tex.create_view(&Default::default());
        let scene_output_view = self.scene_output_tex.create_view(&Default::default());
        if n_blockers > 0 {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("circles -> albedo"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &albedo_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.albedo_pipeline);
            pass.set_bind_group(0, &self.group0, &[]);
            pass.set_vertex_buffer(0, self.circle_buf.slice(0..n_blockers as u64 * stride));
            pass.draw(0..6, 0..n_blockers as u32);
        }

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("lighting"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &scene_output_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.group0, &[]);
            pass.set_bind_group(1, &self.group1, &[]);
            pass.set_pipeline(&self.light_pipeline);
            pass.draw(0..3, 0..1);
            if n_total > n_blockers {
                pass.set_pipeline(&self.body_pipeline);
                pass.set_vertex_buffer(0, self.circle_buf.slice(0..n_total as u64 * stride));
                pass.draw(0..6, n_blockers as u32..n_total as u32);
            }
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("present scaled scene"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(background_clear(self.srgb_out || self.hdr)),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.present_pipeline);
            pass.set_bind_group(0, &self.group0, &[]);
            pass.set_bind_group(1, &self.group1, &[]);
            pass.set_bind_group(2, &self.present_group, &[]);
            let (out_w, out_h) = (self.output_size.0 as f32, self.output_size.1 as f32);
            if let Some((x, y, w, h)) = self.scene_rect {
                let (x, y) = ((x as f32).min(out_w - 1.0), (y as f32).min(out_h - 1.0));
                let (w, h) = (
                    (w as f32).min(out_w - x).max(1.0),
                    (h as f32).min(out_h - y).max(1.0),
                );
                pass.set_viewport(x, y, w, h, 0.0, 1.0);
            }
            pass.draw(0..3, 0..1);
            // menu / FPS panel and controls bar: on top of the upscaled scene, at
            // native resolution
            if overlay_rect[2] > 0.0 || self.bar_rect[2] > 0.0 {
                pass.set_viewport(0.0, 0.0, out_w, out_h, 0.0, 1.0);
                pass.set_pipeline(&self.overlay_pipeline);
                pass.draw(0..6, 0..2);
            }
        }
        self.queue.submit([encoder.finish()]);
    }
}

/// Colour of the output outside the scene (the controls bar background).
fn background_clear(srgb_out: bool) -> wgpu::Color {
    let channel = |v: u8| {
        let c = v as f64 / 255.0;
        if srgb_out {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        } else {
            c
        }
    };
    wgpu::Color {
        r: channel(0x1f),
        g: channel(0x4d),
        b: channel(0x0f),
        a: 1.0,
    }
}

static HDR_DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Force SDR output (used when the previous start crashed).
pub fn disable_hdr() {
    HDR_DISABLED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Surface format used for HDR output.
const HDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// HDR is on by default on Apple platforms (EDR on iPhone / Mac). Elsewhere it is untested,
/// so it is opt-in with `BOIBY_HDR=1`. `BOIBY_NO_HDR=1` forces SDR everywhere.
fn hdr_allowed() -> bool {
    if HDR_DISABLED.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    if std::env::var_os("BOIBY_NO_HDR").is_some() {
        return false;
    }
    cfg!(any(target_os = "ios", target_os = "macos")) || std::env::var_os("BOIBY_HDR").is_some()
}

/// How many times SDR white the display can show, or `None` if unknown.
fn display_headroom(surface: &wgpu::Surface, adapter: &wgpu::Adapter) -> Option<f32> {
    #[cfg(target_os = "ios")]
    {
        // wgpu cannot read the EDR headroom on iOS yet, so ask UIKit directly.
        let _ = (surface, adapter);
        ios_edr::headroom().map(|h| h.clamp(1.0, MAX_HEADROOM))
    }
    #[cfg(not(target_os = "ios"))]
    {
        let info = surface.display_hdr_info(adapter);
        let apple = info.headroom;
        // The *current* headroom can read 1.0 until HDR content is on screen, so fall back to
        // what the display could reach.
        let h = apple
            .and_then(|h| h.current.filter(|c| *c > 1.05).or(h.potential))
            .or_else(|| info.tone_map_headroom());
        h.filter(|h| h.is_finite())
            .map(|h| h.clamp(1.0, MAX_HEADROOM))
    }
}

#[cfg(target_os = "ios")]
mod ios_edr {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send, sel};

    /// `UIScreen.main`'s EDR headroom (iOS 16+): the live value when it is above 1, else the
    /// potential one. `None` when unavailable (older iOS) or the screen has no HDR.
    pub fn headroom() -> Option<f32> {
        // SAFETY: plain Objective-C getters on UIScreen, called from the main thread (the
        // renderer runs on winit's main thread); every selector is checked first.
        unsafe {
            let screen: *mut AnyObject = msg_send![class!(UIScreen), mainScreen];
            if screen.is_null() {
                return None;
            }
            let has_current: bool = msg_send![screen, respondsToSelector: sel!(currentEDRHeadroom)];
            let has_potential: bool =
                msg_send![screen, respondsToSelector: sel!(potentialEDRHeadroom)];
            let current: f64 = if has_current {
                msg_send![screen, currentEDRHeadroom]
            } else {
                1.0
            };
            let potential: f64 = if has_potential {
                msg_send![screen, potentialEDRHeadroom]
            } else {
                1.0
            };
            let h = if current > 1.05 { current } else { potential };
            (h.is_finite() && h > 1.0).then_some(h as f32)
        }
    }
}

/// Size of the drawable area in physical pixels. On iOS the Metal-backed view and touch
/// coordinates cover the full screen, while `inner_size()` is restricted to the safe area.
pub fn window_pixels(window: &winit::window::Window) -> winit::dpi::PhysicalSize<u32> {
    if cfg!(target_os = "ios") {
        window.outer_size()
    } else {
        window.inner_size()
    }
}

/// A window surface plus the renderer that draws into it.
pub struct Gpu {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    renderer: Renderer,
    adapter: wgpu::Adapter,
    adapter_name: String,
    hdr: bool,
    frames: u32,
}

impl Gpu {
    pub fn new(
        window: Arc<winit::window::Window>,
        display: winit::event_loop::OwnedDisplayHandle,
        background: &[u32],
        render_size: (u32, u32),
    ) -> Result<Self, String> {
        let size = window_pixels(&window);
        let instance = wgpu::Instance::new(
            wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(display)),
        );
        let surface = instance
            .create_surface(window)
            .map_err(|e| format!("cannot create surface: {e}"))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::from_env().unwrap_or_default(),
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("no suitable GPU adapter: {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("boiby"),
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .map_err(|e| format!("cannot create GPU device: {e}"))?;
        let mut adapter_name = adapter.get_info().name;

        let caps = surface.get_capabilities(&adapter);
        // HDR: an Rgba16Float surface in linear extended sRGB (scRGB), where 1.0 is SDR white
        // and larger values are brighter than white. Only used when the display really has
        // headroom; otherwise (or if the surface can't do it) we stay on the SDR path.
        let hdr_headroom = if hdr_allowed()
            && caps.format_capabilities.iter().any(|f| {
                f.format == HDR_FORMAT
                    && f.color_spaces
                        .contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR)
            }) {
            display_headroom(&surface, &adapter).filter(|h| *h > 1.05)
        } else {
            None
        };
        let hdr = hdr_headroom.is_some();
        if let Some(h) = hdr_headroom {
            // shows up in the FPS panel (F), so HDR can be checked on a device
            adapter_name = format!("{adapter_name} (HDR {h:.1}x)");
        }
        // otherwise we encode sRGB ourselves, so prefer a non-sRGB format
        let format = if hdr {
            HDR_FORMAT
        } else {
            caps.formats
                .iter()
                .copied()
                .find(|f| !f.has_srgb_suffix())
                .or_else(|| caps.formats.first().copied())
                .ok_or("surface supports no formats")?
        };
        let present_mode = if std::env::var_os("BOIBY_NOVSYNC").is_some() {
            wgpu::PresentMode::AutoNoVsync
        } else {
            wgpu::PresentMode::AutoVsync
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: if hdr {
                wgpu::SurfaceColorSpace::ExtendedSrgbLinear
            } else {
                wgpu::SurfaceColorSpace::Auto
            },
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps
                .alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto),
            view_formats: vec![],
        };
        surface.configure(&device, &config);
        let mut renderer = Renderer::new(&device, &queue, format, render_size.0, render_size.1);
        renderer.set_hdr(hdr);
        renderer.set_headroom(hdr_headroom.unwrap_or(1.0));
        renderer.resize(render_size.0, render_size.1, background);
        renderer.set_output_size(config.width, config.height);
        Ok(Self {
            surface,
            device,
            queue,
            config,
            renderer,
            adapter,
            adapter_name,
            hdr,
            frames: 0,
        })
    }

    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub fn set_scene_rect(&mut self, rect: Option<(u32, u32, u32, u32)>) {
        self.renderer.set_scene_rect(rect);
    }

    pub fn set_bar(&mut self, pixels: &[u32], size: (usize, usize), dest: (usize, usize)) {
        self.renderer.set_bar(pixels, size, dest);
    }

    pub fn clear_bar(&mut self) {
        self.renderer.clear_bar();
    }

    /// Resize the swap chain and the scene; `background` is the new pre-rendered backdrop.
    pub fn resize(&mut self, w: u32, h: u32, render_w: u32, render_h: u32, background: &[u32]) {
        self.config.width = w.max(1);
        self.config.height = h.max(1);
        self.surface.configure(&self.device, &self.config);
        self.renderer
            .resize(render_w.max(1), render_h.max(1), background);
        self.renderer
            .set_output_size(self.config.width, self.config.height);
    }

    pub fn render(&mut self, frame: &FrameInput) {
        use wgpu::CurrentSurfaceTexture as S;
        let texture = match self.surface.get_current_texture() {
            S::Success(t) => t,
            S::Suboptimal(t) => {
                self.surface.configure(&self.device, &self.config);
                t
            }
            S::Outdated | S::Lost => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            S::Timeout | S::Occluded | S::Validation => return,
        };
        if self.hdr {
            // The headroom moves with screen brightness and ambient light.
            if self.frames % HEADROOM_POLL_FRAMES == 0 {
                if let Some(h) = display_headroom(&self.surface, &self.adapter) {
                    self.renderer.set_headroom(h);
                }
            }
            self.frames = self.frames.wrapping_add(1);
        }
        let view = texture.texture.create_view(&Default::default());
        self.renderer
            .set_output_size(texture.texture.width(), texture.texture.height());
        self.renderer.render(&view, frame);
        self.queue.present(texture);
    }
}

/// Headless helpers shared by the tests.
#[cfg(test)]
pub mod testing {
    use super::*;

    /// A device without a window, or `None` if this machine has no usable adapter.
    pub fn headless_device() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .ok()?;
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .ok()
    }

    /// Render one frame offscreen and read it back as 0x00RRGGBB.
    /// Returns `None` (and says so) when there is no GPU to test with.
    pub fn render_offscreen(
        w: usize,
        h: usize,
        background: &[u32],
        frame: &FrameInput,
    ) -> Option<Vec<u32>> {
        let Some((device, queue)) = headless_device() else {
            eprintln!("no GPU adapter available: skipping");
            return None;
        };
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer = Renderer::new(&device, &queue, format, w as u32, h as u32);
        renderer.resize(w as u32, h as u32, background);
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("target"),
            size: wgpu::Extent3d {
                width: w as u32,
                height: h as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        renderer.render(&target.create_view(&Default::default()), frame);

        let row_bytes = (w * 4).next_multiple_of(256);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: (row_bytes * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes as u32),
                    rows_per_image: Some(h as u32),
                },
            },
            wgpu::Extent3d {
                width: w as u32,
                height: h as u32,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |r| r.expect("map failed"));
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("poll failed");
        let data = slice.get_mapped_range().expect("map range failed");
        let mut out = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let i = y * row_bytes + x * 4;
                out.push((data[i] as u32) << 16 | (data[i + 1] as u32) << 8 | data[i + 2] as u32);
            }
        }
        Some(out)
    }
}
