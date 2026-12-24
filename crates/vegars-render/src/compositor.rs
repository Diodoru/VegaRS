//! The GPU compositor: executes a [`Scene`] with `wgpu`.
//!
//! Passes, all into 16-bit float targets holding premultiplied alpha:
//!
//! 1. **content** — one layer into the `layer` target: YUV to RGB
//!    conversion (or picture, or solid colour), chroma key, mask, colour
//!    grading, pan/crop;
//! 2. **blur** — separable Gaussian passes on the layer, when it has blur;
//! 3. **add** — the layer added to the `track` target, weighted by its gain,
//!    so that the two sides of a crossfade sum up; the sides of a
//!    **transition** are first mixed according to its kind;
//! 4. **track** — the track laid over the `accum` target with its opacity, or
//!    **blend** when it has a blend mode;
//! 5. **adjust** — for an adjustment event, `accum` graded (and blurred)
//!    before the track above it is composited; **masked** shows the result
//!    through its mask, if it has one;
//! 6. **present** — `accum` over black into the 8-bit output texture, which
//!    the UI displays directly;
//! 7. **luma**, **chroma** — for exports, `accum` converted to the two planes
//!    the video encoders take, read back by [`crate::readback`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use vegars_core::keying::chroma;
use vegars_core::{
    BlendMode, ChromaKey, Mask, MaskShape, MediaId, MediaSource, Time, Transform2D, TransitionKind, VideoFx,
};
use vegars_media::color::range_scale;
use vegars_media::{ColorMatrix, PixelLayout, RgbaImage, VideoFrame};

use crate::lut::Cube;
use crate::scene::{Layer, LayerContent, Scene, TransitionScene};
use crate::text::{lacks_font, rasterize, retry_failed_fonts, whole_title, TextSpec};

/// Format of the intermediate targets.
const WORK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Format of the output texture.
pub const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Formats of the two planes of NV12.
const LUMA_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;
const CHROMA_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg8Unorm;
/// Uploaded frames kept on the GPU, most recently used last.
const FRAME_TEXTURES: usize = 16;
/// Memory these frames can take, in bytes. The last one is always kept.
const FRAME_BYTES: usize = 512 * 1024 * 1024;
/// Memory for the last frame of each media, in bytes.
const LAST_BYTES: usize = 256 * 1024 * 1024;

/// Take out the first of `frames` until they fit in `budget`, or `least` are left.
fn trim_to<T>(frames: &mut Vec<T>, budget: usize, least: usize, frame: impl Fn(&T) -> &Arc<VideoFrame>) {
    let mut bytes: usize = frames.iter().map(|entry| frame(entry).byte_size()).sum();
    let mut extra = 0;
    while bytes > budget && extra + least < frames.len() {
        bytes -= frame(&frames[extra]).byte_size();
        extra += 1;
    }
    frames.drain(..extra);
}
/// Rasterised titles kept on the GPU, unless a picture shows more.
const TEXT_TEXTURES: usize = 8;
/// Memory they can take, in bytes, unless a picture shows more.
const TEXT_BYTES: usize = 256 * 1024 * 1024;
/// Taps on each side of the centre in the blur shader.
const BLUR_TAPS: f32 = 16.0;

/// Where the compositor gets the frames of the media it draws.
pub trait FrameSource {
    /// The frame of `media` at `source`, or `None` if it is not available
    /// (yet): the compositor then keeps showing the last frame of that media.
    /// `reversed` tells that the media is played backwards on the timeline.
    fn frame(&mut self, media: MediaId, source: Time, reversed: bool) -> Option<Arc<VideoFrame>>;

    /// Called before the frames of each picture are asked for.
    fn next_picture(&mut self) {}
}

/// Uniform block of the shaders (see `shader.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Params {
    row0: [f32; 4],
    row1: [f32; 4],
    color: [f32; 4],
    yuv: [f32; 4],
    range: [f32; 4],
    grade: [f32; 4],
    misc: [f32; 4],
    extra: [f32; 4],
    lift: [f32; 4],
    gamma: [f32; 4],
    gain: [f32; 4],
    key: [f32; 4],
    key_more: [f32; 4],
    mask: [f32; 4],
    mask_more: [f32; 4],
}

impl Params {
    /// A neutral grade: the colour passes through unchanged.
    fn new() -> Self {
        Self { grade: [1.0, 0.0, 1.0, 0.0], gamma: [1.0; 4], gain: [1.0; 4], ..Default::default() }
    }

    fn with_fx(mut self, fx: &VideoFx) -> Self {
        self.grade = [2.0_f32.powf(fx.exposure), fx.contrast, fx.saturation, fx.temperature];
        self.misc[0] = fx.tint;
        self.lift[..3].copy_from_slice(&fx.wheels.lift);
        self.gamma[..3].copy_from_slice(&fx.wheels.gamma.map(|gamma| 1.0 / gamma));
        self.gain[..3].copy_from_slice(&fx.wheels.gain);
        self.gain[3] = fx.lut.map_or(0.0, |lut| lut.amount);
        self
    }

    fn with_key(mut self, key: &ChromaKey) -> Self {
        let [cb, cr] = chroma(key.color);
        self.key = [cb, cr, key.tolerance, key.softness];
        self.key_more[..2].copy_from_slice(&[f32::from(u8::from(key.enabled)), key.spill]);
        self
    }

    /// `aspect` is that of the picture the mask is on.
    fn with_mask(mut self, mask: &Mask, aspect: f32) -> Self {
        let shape = match mask.shape {
            MaskShape::None => 0.0,
            MaskShape::Ellipse => 1.0,
            MaskShape::Rectangle => 2.0,
        };
        self.key_more[3] = aspect;
        self.mask = [mask.center[0], mask.center[1], mask.size[0] * aspect / 2.0, mask.size[1] / 2.0];
        let inverted = f32::from(u8::from(mask.inverted));
        self.mask_more = [shape, mask.feather, mask.rotation.to_radians(), inverted];
        self
    }

    fn bytes(&self) -> Vec<u8> {
        let common = [self.row0, self.row1, self.color, self.yuv, self.range, self.grade, self.misc, self.extra];
        let effects = [self.lift, self.gamma, self.gain, self.key, self.key_more, self.mask, self.mask_more];
        common.iter().chain(&effects).flatten().flat_map(|value| value.to_ne_bytes()).collect()
    }
}

/// A render target with its view.
struct Target {
    view: wgpu::TextureView,
}

struct Targets {
    size: (u32, u32),
    /// Aspect ratio of the frame: that of the project, which the size has only
    /// give or take the rounding of its sides.
    aspect: f32,
    accum: Target,
    /// Second composite target, swapped with `accum` by the passes that read
    /// it: adjustments and blend modes.
    spare: Target,
    track: Target,
    layer: Target,
    scratch: Target,
    /// Both sides of a transition; created when the first one is drawn.
    sides: Option<[Target; 2]>,
    output: wgpu::Texture,
    output_view: wgpu::TextureView,
    /// Created the first time a picture is converted for an encoder.
    yuv: Option<YuvTargets>,
}

/// The picture as the video encoders take it (NV12).
struct YuvTargets {
    luma: wgpu::Texture,
    luma_view: wgpu::TextureView,
    /// Cb and Cr, interleaved, at half size.
    chroma: wgpu::Texture,
    chroma_view: wgpu::TextureView,
}

/// A colour table on the graphics card.
struct LutTexture {
    view: wgpu::TextureView,
    size: usize,
    /// The file it was read from, as it was then.
    stamp: Option<(u64, SystemTime)>,
}

/// What changes when a file is written again: its size and its date.
fn stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

/// Textures of something uploaded: up to three planes, and its aspect ratio.
struct Picture {
    views: Vec<wgpu::TextureView>,
    mode: f32,
    aspect: f32,
    /// How many times wider and higher than the frame it is, all around it, for
    /// a title that goes out of it (see [`whole_title`]). 1 for the others.
    grown: [f32; 2],
    matrix: [f32; 4],
    range: [f32; 4],
}

pub struct Compositor {
    device: wgpu::Device,
    queue: wgpu::Queue,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniforms: wgpu::Buffer,
    content: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
    add: wgpu::RenderPipeline,
    over: wgpu::RenderPipeline,
    adjust: wgpu::RenderPipeline,
    masked: wgpu::RenderPipeline,
    present: wgpu::RenderPipeline,
    transition: wgpu::RenderPipeline,
    blend: wgpu::RenderPipeline,
    luma: wgpu::RenderPipeline,
    chroma: wgpu::RenderPipeline,
    /// 1x1 texture bound where a pass has no use for a texture slot.
    blank: wgpu::TextureView,
    /// The same for the slot of the LUT.
    blank_lut: wgpu::TextureView,
    /// The LUTs read so far; `None` for those that cannot be.
    luts: HashMap<PathBuf, Option<Arc<LutTexture>>>,
    targets: Option<Targets>,
    /// Uploaded frames, keyed by the address of the frame they hold alive.
    frames: Vec<(Arc<VideoFrame>, Arc<Picture>)>,
    /// Titles, and whether each was drawn without its font; most recently used
    /// last.
    texts: Vec<(TextSpec, bool, Arc<Picture>)>,
    /// Last frame drawn for each media, shown while the next one is decoding;
    /// most recently used last.
    last: Vec<(MediaId, Arc<VideoFrame>)>,
    /// The media these frames are from.
    media: Vec<Arc<MediaSource>>,
}

impl Compositor {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vegars compositor"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vegars pass"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture_entry(2),
                texture_entry(3),
                texture_entry(4),
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vegars pass"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |label, vertex, fragment, format, blend| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vertex),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(blend),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let additive = {
            let sum = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            };
            wgpu::BlendState { color: sum, alpha: sum }
        };
        let replace = wgpu::BlendState::REPLACE;
        let content = pipeline("content", "vs_layer", "fs_content", WORK_FORMAT, replace);
        let blur = pipeline("blur", "vs_full", "fs_blur", WORK_FORMAT, replace);
        let add = pipeline("add", "vs_full", "fs_add", WORK_FORMAT, additive);
        let over =
            pipeline("track", "vs_full", "fs_track", WORK_FORMAT, wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        let adjust = pipeline("adjust", "vs_full", "fs_adjust", WORK_FORMAT, replace);
        let masked = pipeline("masked", "vs_full", "fs_masked", WORK_FORMAT, replace);
        let present = pipeline("present", "vs_full", "fs_present", OUTPUT_FORMAT, replace);
        let transition = pipeline("transition", "vs_full", "fs_transition", WORK_FORMAT, additive);
        let blend = pipeline("blend", "vs_full", "fs_blend", WORK_FORMAT, replace);
        let luma = pipeline("luma", "vs_full", "fs_luma", LUMA_FORMAT, replace);
        let chroma = pipeline("chroma", "vs_full", "fs_chroma", CHROMA_FORMAT, replace);

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("vegars linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vegars params"),
            size: Params::new().bytes().len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let blank_lut = lut_texture(&device, &queue, 1, &[0; 8]);
        // A render looks for its fonts again, as it does for its other files.
        retry_failed_fonts();
        let mut compositor = Self {
            blank_lut,
            luts: HashMap::new(),
            blank: device
                .create_texture(&Self::texture_descriptor((1, 1), wgpu::TextureFormat::R8Unorm, true))
                .create_view(&Default::default()),
            device,
            queue,
            layout,
            sampler,
            uniforms,
            content,
            blur,
            add,
            over,
            adjust,
            masked,
            present,
            transition,
            blend,
            luma,
            chroma,
            targets: None,
            frames: Vec::new(),
            texts: Vec::new(),
            last: Vec::new(),
            media: Vec::new(),
        };
        compositor.resize(16, 16);
        compositor
    }

    fn texture_descriptor(
        size: (u32, u32),
        format: wgpu::TextureFormat,
        upload: bool,
    ) -> wgpu::TextureDescriptor<'static> {
        let usage = if upload {
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST
        } else {
            wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
        };
        wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: size.0.max(1), height: size.1.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        }
    }

    /// Size of the output, in pixels.
    pub fn size(&self) -> (u32, u32) {
        self.targets.as_ref().map_or((0, 0), |targets| targets.size)
    }

    /// Set the size of the output. Returns whether the output texture was
    /// recreated (its view must then be registered again where it is displayed).
    pub fn resize(&mut self, width: u32, height: u32) -> bool {
        let size = (width.max(1), height.max(1));
        if self.targets.as_ref().is_some_and(|targets| targets.size == size) {
            return false;
        }
        let target = || {
            let texture = self.device.create_texture(&Self::texture_descriptor(size, WORK_FORMAT, false));
            Target { view: texture.create_view(&Default::default()) }
        };
        let output = self.device.create_texture(&Self::texture_descriptor(size, OUTPUT_FORMAT, false));
        self.targets = Some(Targets {
            size,
            aspect: size.0 as f32 / size.1 as f32,
            accum: target(),
            spare: target(),
            track: target(),
            layer: target(),
            scratch: target(),
            sides: None,
            output_view: output.create_view(&Default::default()),
            output,
            yuv: None,
        });
        // Titles are rasterised for a frame size.
        self.texts.clear();
        true
    }

    /// Give the frame the shape of a project of this size, when the output is
    /// not at its size. To be called after [`Self::resize`].
    pub fn set_shape(&mut self, width: u32, height: u32) {
        if let Some(targets) = &mut self.targets {
            targets.aspect = width.max(1) as f32 / height.max(1) as f32;
        }
    }

    /// The finished picture, for display.
    pub fn output_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.output_view)
    }

    /// Upload pixel data as a texture.
    fn upload(
        &self,
        size: (u32, u32),
        format: wgpu::TextureFormat,
        bytes_per_pixel: u32,
        data: &[u8],
    ) -> wgpu::TextureView {
        let descriptor = Self::texture_descriptor(size, format, true);
        let texture = self.device.create_texture(&descriptor);
        let expected = (size.0 * size.1 * bytes_per_pixel) as usize;
        if data.len() >= expected && expected > 0 {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &data[..expected],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(size.0 * bytes_per_pixel),
                    rows_per_image: Some(size.1),
                },
                descriptor.size,
            );
        }
        texture.create_view(&Default::default())
    }

    /// Textures of a decoded frame, uploaded once and then reused.
    fn frame_picture(&mut self, frame: &Arc<VideoFrame>) -> Arc<Picture> {
        if let Some(position) = self.frames.iter().position(|(cached, _)| Arc::ptr_eq(cached, frame)) {
            let entry = self.frames.remove(position);
            let picture = Arc::clone(&entry.1);
            self.frames.push(entry);
            return picture;
        }
        let plane_formats: &[wgpu::TextureFormat] = match frame.layout {
            PixelLayout::Yuv420p => &[wgpu::TextureFormat::R8Unorm; 3],
            PixelLayout::Nv12 => &[wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm],
            PixelLayout::Rgba => &[OUTPUT_FORMAT],
        };
        let views = plane_formats
            .iter()
            .enumerate()
            .map(|(plane, format)| {
                let (width, height, bytes) = frame.plane_size(plane);
                self.upload((width, height), *format, bytes, frame.planes.get(plane).map_or(&[], Vec::as_slice))
            })
            .collect();
        let [y_scale, y_offset, c_scale] = range_scale(frame.full_range);
        let picture = Arc::new(Picture {
            views,
            mode: match frame.layout {
                PixelLayout::Rgba => 1.0,
                PixelLayout::Yuv420p => 2.0,
                PixelLayout::Nv12 => 3.0,
            },
            aspect: frame.width as f32 / frame.height.max(1) as f32,
            grown: [1.0; 2],
            matrix: frame.matrix.coefficients(),
            range: [y_scale, y_offset, c_scale, 0.0],
        });
        self.frames.push((Arc::clone(frame), Arc::clone(&picture)));
        if self.frames.len() > FRAME_TEXTURES {
            self.frames.remove(0);
        }
        trim_to(&mut self.frames, FRAME_BYTES, 1, |(frame, _)| frame);
        picture
    }

    fn rgba_picture(&self, image: &RgbaImage, grown: [f32; 2]) -> Picture {
        Picture {
            views: vec![self.upload((image.width, image.height), OUTPUT_FORMAT, 4, &image.pixels)],
            mode: 1.0,
            aspect: image.width as f32 / image.height.max(1) as f32,
            grown,
            matrix: [0.0; 4],
            range: [1.0, 0.0, 1.0, 0.0],
        }
    }

    fn text_picture(&mut self, spec: TextSpec, grown: [f32; 2]) -> Arc<Picture> {
        // Its font may be back since it was drawn.
        let lacking = lacks_font(&spec);
        let known = self
            .texts
            .iter()
            .position(|(cached, lacked, picture)| *cached == spec && *lacked == lacking && picture.grown == grown);
        let known = known.map(|index| self.texts.remove(index).2);
        let picture = known.unwrap_or_else(|| Arc::new(self.rgba_picture(&rasterize(&spec), grown)));
        self.texts.push((spec, lacking, Arc::clone(&picture)));
        picture
    }

    /// The titles it keeps, by the address of their pictures.
    #[cfg(test)]
    pub(crate) fn kept_titles(&self) -> Vec<*const ()> {
        self.texts.iter().map(|(.., picture)| Arc::as_ptr(picture).cast()).collect()
    }

    /// The LUT in the file at `path`, read the first time it is asked for.
    fn lut(&mut self, path: &Path) -> Option<Arc<LutTexture>> {
        if let Some(known) = self.luts.get(path) {
            return known.clone();
        }
        let stamp = stamp(path);
        let read = match Cube::read(path) {
            Ok(cube) => {
                let view = lut_texture(&self.device, &self.queue, cube.size as u32, &cube.texels());
                Some(Arc::new(LutTexture { view, size: cube.size, stamp }))
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), error, "LUT not read");
                None
            }
        };
        self.luts.insert(path.to_owned(), read.clone());
        read
    }

    /// Try the LUTs and the fonts that could not be read again, and read the
    /// LUTs that were written since.
    pub fn retry_failed(&mut self) {
        let is_current = |path: &Path, lut: &LutTexture| stamp(path).is_none_or(|now| lut.stamp == Some(now));
        self.luts.retain(|path, lut| lut.as_ref().is_some_and(|lut| is_current(path, lut)));
        retry_failed_fonts();
    }

    /// Run one pass: draw with `pipeline` into `target`, reading up to three textures.
    fn pass(
        &self,
        pipeline: &wgpu::RenderPipeline,
        target: &wgpu::TextureView,
        clear: bool,
        params: &Params,
        textures: &[&wgpu::TextureView],
    ) {
        self.pass_with_lut(pipeline, target, clear, params, textures, None);
    }

    /// The same, for a pass that grades: with the LUT of `fx`, if it has one.
    fn pass_with_lut(
        &self,
        pipeline: &wgpu::RenderPipeline,
        target: &wgpu::TextureView,
        clear: bool,
        params: &Params,
        textures: &[&wgpu::TextureView],
        lut: Option<&LutTexture>,
    ) {
        let mut params = *params;
        params.key_more[2] = lut.map_or(0.0, |lut| lut.size as f32);
        self.queue.write_buffer(&self.uniforms, 0, &params.bytes());
        let texture =
            |index: usize| wgpu::BindingResource::TextureView(textures.get(index).copied().unwrap_or(&self.blank));
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: texture(0) },
                wgpu::BindGroupEntry { binding: 3, resource: texture(1) },
                wgpu::BindGroupEntry { binding: 4, resource: texture(2) },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(lut.map_or(&self.blank_lut, |lut| &lut.view)),
                },
            ],
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let load = if clear { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..6, 0..1);
        }
        // Each pass is submitted on its own: the uniform buffer is rewritten
        // for the next one, and writes only take effect between submissions.
        self.queue.submit([encoder.finish()]);
    }

    /// Blur `target` in place with a Gaussian of `radius` output pixels, via `scratch`.
    fn blur_pass(&self, target: &wgpu::TextureView, scratch: &wgpu::TextureView, size: (u32, u32), radius: f32) {
        // The radius is about two standard deviations. The shader has a
        // fixed number of taps: for large blurs they are spread further apart.
        let mut sigma = radius / 2.0;
        let step = (3.0 * sigma / BLUR_TAPS).max(1.0);
        if step > 1.0 {
            // What would fall between them is blurred away first, with a
            // deviation of half a step. The squares of deviations add up.
            self.blur_pass(target, scratch, size, step);
            sigma = (sigma * sigma - step * step / 4.0).sqrt();
        }
        let mut params = Params::new();
        params.extra[0] = sigma / step;
        params.misc[2] = step / size.0 as f32;
        self.pass(&self.blur, scratch, false, &params, &[target]);
        params.misc[2] = 0.0;
        params.misc[3] = step / size.1 as f32;
        self.pass(&self.blur, target, false, &params, &[scratch]);
    }

    /// Tell which media the next pictures are made of. The last frame of a media
    /// that is not the same file any more, in another project for example, is
    /// not shown while waiting for the next one.
    pub fn follow_media(&mut self, media: &[Arc<MediaSource>]) {
        let unchanged = |(a, b): (&Arc<MediaSource>, &Arc<MediaSource>)| Arc::ptr_eq(a, b);
        if self.media.len() == media.len() && self.media.iter().zip(media).all(unchanged) {
            return;
        }
        let known = &self.media;
        let path = |media: &[Arc<MediaSource>], id| media.iter().find(|m| m.id == id).map(|m| m.path.clone());
        self.last.retain(|(id, _)| path(media, *id).is_some_and(|new| path(known, *id) == Some(new)));
        self.media = media.to_vec();
    }

    /// Resolve what a layer shows into textures and shader parameters.
    fn layer_picture(
        &mut self,
        layer: &Layer,
        frames: &mut dyn FrameSource,
        targets: &Targets,
    ) -> Option<(Params, Option<Arc<Picture>>, f32)> {
        let mut params = Params::new().with_fx(&layer.fx);
        match &layer.content {
            LayerContent::Solid { color } => {
                params.color = *color;
                Some((params, None, targets.aspect))
            }
            LayerContent::Text { text, size, color, position, style } => {
                let spec = TextSpec {
                    text: text.clone(),
                    size: *size,
                    color: *color,
                    position: *position,
                    style: style.clone(),
                    frame: targets.size,
                };
                // What is out of the frame may be brought into it.
                let still = layer.transform == Transform2D::default();
                let (spec, grown) = if still { (spec, [1.0; 2]) } else { whole_title(spec) };
                let picture = self.text_picture(spec, grown);
                params.row0[3] = picture.mode;
                Some((params, Some(picture), targets.aspect))
            }
            LayerContent::Media { media, source, reversed, turns, pixel_aspect } => {
                let known = self.last.iter().position(|(id, _)| id == media).map(|index| self.last.remove(index).1);
                let frame = frames.frame(*media, *source, *reversed).or(known)?;
                self.last.push((*media, Arc::clone(&frame)));
                let picture = self.frame_picture(&frame);
                params.row0[3] = picture.mode;
                params.yuv = picture.matrix;
                params.range = picture.range;
                params.row1[3] = f32::from(*turns);
                let aspect = picture.aspect * pixel_aspect;
                let aspect = if turns % 2 == 1 { 1.0 / aspect } else { aspect };
                Some((params, Some(picture), aspect))
            }
        }
    }

    /// Draw `layer` alone in the `layer` target: its picture, graded, placed
    /// and blurred. Returns whether there was a picture.
    fn draw_layer(&mut self, targets: &Targets, layer: &Layer, frames: &mut dyn FrameSource, blur_scale: f32) -> bool {
        let Some((mut params, picture, aspect)) = self.layer_picture(layer, frames, targets) else { return false };
        let [[a, b, tx], [c, d, ty]] = pan_crop(&layer.transform, aspect, targets.aspect);
        // A larger picture goes out on every side: the mask stays where it is.
        let grown @ [across, down] = picture.as_ref().map_or([1.0; 2], |picture| picture.grown);
        let mut mask = layer.fx.mask;
        mask.center = [0, 1].map(|axis| 0.5 + (mask.center[axis] - 0.5) / grown[axis]);
        mask.size = [mask.size[0] / across, mask.size[1] / down];
        mask.feather /= down;
        params = params.with_key(&layer.fx.key).with_mask(&mask, aspect * across / down);
        params.row0[..3].copy_from_slice(&[a * across, b * down, tx]);
        params.row1[..3].copy_from_slice(&[c * across, d * down, ty]);
        let views: Vec<&wgpu::TextureView> = picture.iter().flat_map(|picture| picture.views.iter()).collect();
        let lut = layer.lut.as_deref().and_then(|path| self.lut(path));
        self.pass_with_lut(&self.content, &targets.layer.view, true, &params, &views, lut.as_deref());
        let radius = layer.fx.blur * blur_scale;
        if radius > 0.05 {
            self.blur_pass(&targets.layer.view, &targets.scratch.view, targets.size, radius);
        }
        true
    }

    /// Add both sides of a transition, mixed, to the `track` target.
    fn draw_transition(
        &mut self,
        targets: &mut Targets,
        scene: &TransitionScene,
        frames: &mut dyn FrameSource,
        blur_scale: f32,
    ) {
        let sides = targets.sides.take().unwrap_or_else(|| {
            let target = || {
                let texture = self.device.create_texture(&Self::texture_descriptor(targets.size, WORK_FORMAT, false));
                Target { view: texture.create_view(&Default::default()) }
            };
            [target(), target()]
        });
        for (side, layer) in sides.iter().zip([&scene.outgoing, &scene.incoming]) {
            let mut weight = Params::new();
            if self.draw_layer(targets, layer, frames, blur_scale) {
                weight.misc[1] = layer.gain;
            }
            self.pass(&self.add, &side.view, true, &weight, &[&targets.layer.view]);
        }
        let kind = match scene.transition.kind {
            TransitionKind::DipToBlack => 0.0,
            TransitionKind::DipToWhite => 1.0,
            TransitionKind::Wipe => 2.0,
            TransitionKind::Push => 3.0,
            TransitionKind::Slide => 4.0,
            TransitionKind::Zoom => 5.0,
            TransitionKind::Flash => 6.0,
            TransitionKind::WhipPan => 7.0,
        };
        let [x, y] = scene.transition.direction.vector();
        let mut params = Params::new();
        params.misc = [kind, scene.progress, x, y];
        self.pass(&self.transition, &targets.track.view, false, &params, &[&sides[0].view, &sides[1].view]);
        targets.sides = Some(sides);
    }

    /// Composite `scene` into the output texture.
    ///
    /// `blur_scale` converts blur radii, expressed in pixels of the project
    /// frame, to pixels of the output (output height / project height).
    pub fn render(&mut self, scene: &Scene, frames: &mut dyn FrameSource, blur_scale: f32) {
        let Some(mut targets) = self.targets.take() else { return };
        let size = targets.size;
        frames.next_picture();
        // Those of the previous picture are all kept: it may be the same one.
        let shown: HashSet<MediaId> = scene.media().collect();
        let least = self.last.iter().filter(|(id, _)| shown.contains(id)).count().max(1);
        self.last.sort_by_key(|(id, _)| shown.contains(id));
        trim_to(&mut self.last, LAST_BYTES, least, |(_, frame)| frame);
        let blur_radius = |fx: &VideoFx, amount: f32| fx.blur * blur_scale * amount;

        // Start from transparent black.
        self.pass(&self.add, &targets.accum.view, true, &Params::new(), &[]);
        for track in &scene.tracks {
            for adjustment in &track.adjustments {
                let mut params = Params::new().with_fx(&adjustment.fx);
                let lut = adjustment.lut.as_deref().and_then(|path| self.lut(path));
                if adjustment.fx.mask.shape != MaskShape::None {
                    // Graded and blurred whole, then shown through the mask.
                    params.misc[1] = 1.0;
                    let below = [&targets.accum.view];
                    self.pass_with_lut(&self.adjust, &targets.spare.view, false, &params, &below, lut.as_deref());
                    let radius = blur_radius(&adjustment.fx, 1.0);
                    if radius > 0.05 {
                        self.blur_pass(&targets.spare.view, &targets.scratch.view, size, radius);
                    }
                    let mut mix = Params::new().with_mask(&adjustment.fx.mask, targets.aspect);
                    mix.misc[1] = adjustment.amount;
                    let both = [&targets.accum.view, &targets.spare.view];
                    self.pass(&self.masked, &targets.scratch.view, false, &mix, &both);
                    std::mem::swap(&mut targets.accum, &mut targets.scratch);
                    continue;
                }
                params.misc[1] = adjustment.amount;
                let below = [&targets.accum.view];
                self.pass_with_lut(&self.adjust, &targets.spare.view, false, &params, &below, lut.as_deref());
                std::mem::swap(&mut targets.accum, &mut targets.spare);
                let radius = blur_radius(&adjustment.fx, adjustment.amount);
                if radius > 0.05 {
                    self.blur_pass(&targets.accum.view, &targets.scratch.view, size, radius);
                }
            }
            if track.layers.is_empty() && track.transition.is_none() {
                continue;
            }
            self.pass(&self.add, &targets.track.view, true, &Params::new(), &[]);
            for layer in &track.layers {
                if !self.draw_layer(&targets, layer, frames, blur_scale) {
                    continue;
                }
                let mut weight = Params::new();
                weight.misc[1] = layer.gain;
                self.pass(&self.add, &targets.track.view, false, &weight, &[&targets.layer.view]);
            }
            if let Some(transition) = &track.transition {
                self.draw_transition(&mut targets, transition, frames, blur_scale);
            }
            let mut level = Params::new();
            level.extra[1] = track.level;
            level.extra[2] = match track.blend {
                BlendMode::Normal => {
                    self.pass(&self.over, &targets.accum.view, false, &level, &[&targets.track.view]);
                    continue;
                }
                BlendMode::Add => 1.0,
                BlendMode::Screen => 2.0,
                BlendMode::Multiply => 3.0,
                BlendMode::Overlay => 4.0,
                BlendMode::Difference => 5.0,
            };
            let below_and_track = [&targets.accum.view, &targets.track.view];
            self.pass(&self.blend, &targets.spare.view, false, &level, &below_and_track);
            std::mem::swap(&mut targets.accum, &mut targets.spare);
        }
        self.pass(&self.present, &targets.output_view, false, &Params::new(), &[&targets.accum.view]);
        self.targets = Some(targets);
        // Those of this picture are all kept: the next one needs them too.
        let bytes = |(spec, ..): &(TextSpec, bool, Arc<Picture>)| spec.frame.0 as usize * spec.frame.1 as usize * 4;
        while self.texts.len() > scene.titles()
            && (self.texts.len() > TEXT_TEXTURES || self.texts.iter().map(bytes).sum::<usize>() > TEXT_BYTES)
        {
            self.texts.remove(0);
        }
    }

    /// Convert the picture last rendered to NV12 (BT.709, video range), as
    /// the video encoders take it. Returns the luma and chroma textures. The
    /// size of the output must be even.
    pub(crate) fn convert_to_nv12(&mut self) -> Option<(&wgpu::Texture, &wgpu::Texture)> {
        let targets = self.targets.as_mut()?;
        let (width, height) = targets.size;
        let yuv = targets.yuv.take().unwrap_or_else(|| {
            let texture = |size, format| self.device.create_texture(&Self::texture_descriptor(size, format, false));
            let luma = texture((width, height), LUMA_FORMAT);
            let chroma = texture((width / 2, height / 2), CHROMA_FORMAT);
            YuvTargets {
                luma_view: luma.create_view(&Default::default()),
                chroma_view: chroma.create_view(&Default::default()),
                luma,
                chroma,
            }
        });
        let [red, blue] = ColorMatrix::Bt709.luma_weights();
        let mut params = Params::new();
        params.yuv = [red, 1.0 - red - blue, blue, 0.0];
        let targets = self.targets.as_ref()?;
        self.pass(&self.luma, &yuv.luma_view, false, &params, &[&targets.accum.view]);
        self.pass(&self.chroma, &yuv.chroma_view, false, &params, &[&targets.accum.view]);
        let yuv = self.targets.as_mut()?.yuv.insert(yuv);
        Some((&yuv.luma, &yuv.chroma))
    }

    /// Read the output back as tightly packed RGBA (for tests and tools).
    pub fn read_pixels(&self) -> Vec<u8> {
        let Some(targets) = &self.targets else { return Vec::new() };
        let (width, height) = targets.size;
        // Rows of a texture-to-buffer copy must be aligned.
        let row = (width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vegars readback"),
            size: u64::from(row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &targets.output,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        if self.device.poll(wgpu::PollType::wait_indefinitely()).is_err() {
            return Vec::new();
        }
        let Ok(mapped) = buffer.slice(..).get_mapped_range() else { return Vec::new() };
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for line in mapped.chunks(row as usize) {
            pixels.extend_from_slice(&line[..(width * 4) as usize]);
        }
        pixels
    }
}

/// A 3D texture of `size` steps in each direction, of 16-bit floats.
fn lut_texture(device: &wgpu::Device, queue: &wgpu::Queue, size: u32, texels: &[u8]) -> wgpu::TextureView {
    let extent = wgpu::Extent3d { width: size, height: size, depth_or_array_layers: size };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("vegars lut"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: WORK_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        texture.as_image_copy(),
        texels,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size * 8), rows_per_image: Some(size) },
        extent,
    );
    texture.create_view(&Default::default())
}

/// The pan/crop matrix of a layer (see [`Transform2D::matrix`]).
fn pan_crop(transform: &Transform2D, content_aspect: f32, frame_aspect: f32) -> [[f32; 3]; 2] {
    transform.matrix(content_aspect, frame_aspect)
}

/// A headless device for offline rendering and tests; `None` without a
/// usable graphics adapter. `wgpu`'s own environment variables apply:
/// `WGPU_BACKEND=vulkan` picks a back-end, and one the platform does not have
/// stands for a machine without a graphics card.
pub fn headless_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
}
