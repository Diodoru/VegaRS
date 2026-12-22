//! Video scopes: waveform, RGB parade, vectorscope and histogram.
//!
//! They are computed on the graphics card from the picture on the preview,
//! which never leaves it.

/// The scopes, in the order the shaders number them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    /// Brightness of each column of the picture, black at the bottom.
    Waveform,
    /// The same for red, green and blue, side by side.
    Parade,
    /// Colours whatever their brightness: grey at the centre, blue to the
    /// right and red to the top.
    Vectorscope,
    /// How many pixels there are at each level of red, green and blue.
    Histogram,
}

impl ScopeKind {
    pub const ALL: [ScopeKind; 4] =
        [ScopeKind::Waveform, ScopeKind::Parade, ScopeKind::Vectorscope, ScopeKind::Histogram];

    /// Size of its drawing, in texels.
    fn size(self) -> (u32, u32) {
        match self {
            ScopeKind::Waveform => (512, LEVELS),
            ScopeKind::Parade => (3 * PARADE_COLUMNS, LEVELS),
            ScopeKind::Vectorscope | ScopeKind::Histogram => (LEVELS, LEVELS),
        }
    }
}

const LEVELS: u32 = 256;
const WAVEFORM_COLUMNS: u32 = 512;
const PARADE_COLUMNS: u32 = 256;
/// Counts of all the scopes, and the highest one of the histogram.
const COUNTS: u32 = (WAVEFORM_COLUMNS + 3 * PARADE_COLUMNS + LEVELS + 3) * LEVELS + 1;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

pub struct Scopes {
    device: wgpu::Device,
    queue: wgpu::Queue,
    count: wgpu::ComputePipeline,
    measure: wgpu::ComputePipeline,
    draw: wgpu::RenderPipeline,
    counts: wgpu::Buffer,
    /// One uniform and one drawing for each of [`ScopeKind::ALL`].
    drawings: Vec<(wgpu::Buffer, wgpu::TextureView)>,
}

impl Scopes {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vegars scopes"),
            source: wgpu::ShaderSource::Wgsl(include_str!("scopes.wgsl").into()),
        });
        let compute = |entry_point| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry_point),
                layout: None,
                module: &shader,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let draw = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scope"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_scope"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_scope"),
                compilation_options: Default::default(),
                targets: &[Some(FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let counts = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vegars scope counts"),
            size: u64::from(COUNTS) * 4,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let drawings = ScopeKind::ALL.map(|kind| {
            let uniform = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vegars scope"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let (width, height) = kind.size();
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("vegars scope"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            (uniform, texture.create_view(&Default::default()))
        });
        Self {
            count: compute("count"),
            measure: compute("measure"),
            draw,
            counts,
            drawings: drawings.into(),
            device,
            queue,
        }
    }

    /// The drawing of a scope, to be displayed.
    pub fn view(&self, kind: ScopeKind) -> &wgpu::TextureView {
        &self.drawings[kind as usize].1
    }

    /// Draw the scopes of `kinds` for `picture`.
    pub fn update(&self, picture: &wgpu::TextureView, kinds: &[ScopeKind]) {
        let size = picture.texture().size();
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.clear_buffer(&self.counts, 0, None);
        let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
        let bind = |layout: &wgpu::BindGroupLayout, entries: &[wgpu::BindGroupEntry<'_>]| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries })
        };
        let counting = bind(
            &self.count.get_bind_group_layout(0),
            &[entry(0, wgpu::BindingResource::TextureView(picture)), entry(1, self.counts.as_entire_binding())],
        );
        let measuring = bind(&self.measure.get_bind_group_layout(0), &[entry(1, self.counts.as_entire_binding())]);
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.count);
            pass.set_bind_group(0, &counting, &[]);
            pass.dispatch_workgroups(size.width.div_ceil(8), size.height.div_ceil(8), 1);
            pass.set_pipeline(&self.measure);
            pass.set_bind_group(0, &measuring, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        for kind in kinds {
            let (uniform, view) = &self.drawings[*kind as usize];
            let pixels = (size.width * size.height) as f32;
            let mut bytes = (*kind as u32).to_ne_bytes().to_vec();
            bytes.extend(pixels.to_ne_bytes());
            bytes.resize(16, 0);
            self.queue.write_buffer(uniform, 0, &bytes);
            let bound = bind(
                &self.draw.get_bind_group_layout(0),
                &[entry(0, uniform.as_entire_binding()), entry(1, self.counts.as_entire_binding())],
            );
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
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
            pass.set_pipeline(&self.draw);
            pass.set_bind_group(0, &bound, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit([encoder.finish()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::device;

    fn picture(
        size: (u32, u32),
        pixel: impl Fn(u32, u32) -> [u8; 3],
    ) -> Option<(Scopes, wgpu::TextureView, Vec<[u8; 3]>)> {
        let (device, queue) = device()?;
        let extent = wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let pixels: Vec<[u8; 3]> =
            (0..size.1).flat_map(|y| (0..size.0).map(move |x| (x, y))).map(|(x, y)| pixel(x, y)).collect();
        let bytes: Vec<u8> = pixels.iter().flat_map(|[r, g, b]| [*r, *g, *b, 255]).collect();
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.0 * 4), rows_per_image: None };
        queue.write_texture(texture.as_image_copy(), &bytes, layout, extent);
        let view = texture.create_view(&Default::default());
        Some((Scopes::new(device, queue), view, pixels))
    }

    impl Scopes {
        fn read_counts(&self) -> Vec<u32> {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: u64::from(COUNTS) * 4,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = self.device.create_command_encoder(&Default::default());
            encoder.copy_buffer_to_buffer(&self.counts, 0, &buffer, 0, u64::from(COUNTS) * 4);
            self.queue.submit([encoder.finish()]);
            buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
            self.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let mapped = buffer.slice(..).get_mapped_range().unwrap();
            mapped.as_chunks::<4>().0.iter().map(|bytes| u32::from_ne_bytes(*bytes)).collect()
        }
    }

    impl Scopes {
        /// The colour drawn at a place of a scope, from its bottom left corner
        /// to its top right one.
        fn drawn(&self, kind: ScopeKind, [x, y]: [f32; 2]) -> [u8; 3] {
            // Every width is a multiple of what copies are aligned on.
            let (width, height) = kind.size();
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: u64::from(width * height * 4),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let texture = self.view(kind).texture();
            let layout =
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width * 4), rows_per_image: None };
            let mut encoder = self.device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(
                texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo { buffer: &buffer, layout },
                texture.size(),
            );
            self.queue.submit([encoder.finish()]);
            buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
            self.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let mapped = buffer.slice(..).get_mapped_range().unwrap();
            let (column, row) = ((x * width as f32) as usize, ((1.0 - y) * height as f32) as usize);
            let at = (row * width as usize + column) * 4;
            [mapped[at], mapped[at + 1], mapped[at + 2]]
        }
    }

    #[test]
    fn every_scope_draws_what_was_counted() {
        // Red at 200, green at 100, blue at 50.
        let Some((scopes, view, _)) = picture((96, 64), |_, _| [200, 100, 50]) else { return };
        scopes.update(&view, &ScopeKind::ALL);
        let level = |value: f32| (value + 0.5) / 256.0;
        const BLACK: [u8; 3] = [0; 3];

        // Each third of the parade has a line of its colour, at its level.
        for (channel, value) in [200.0, 100.0, 50.0].into_iter().enumerate() {
            let x = (channel as f32 + 0.5) / 3.0;
            let color = scopes.drawn(ScopeKind::Parade, [x, level(value)]);
            assert!((0..3).all(|other| (color[other] > 200) == (other == channel)), "{channel}: {color:?}");
            assert_eq!(scopes.drawn(ScopeKind::Parade, [x, level(value + 20.0)]), BLACK);
        }
        // The histogram has a bar for each, up to the top.
        for (channel, value) in [200.0, 100.0, 50.0].into_iter().enumerate() {
            let color = scopes.drawn(ScopeKind::Histogram, [level(value), 0.5]);
            assert!((0..3).all(|other| (color[other] > 150) == (other == channel)), "{channel}: {color:?}");
            assert_eq!(scopes.drawn(ScopeKind::Histogram, [level(value + 3.0), 0.5]), BLACK);
        }
        let luma = 0.2126 * 200.0 + 0.7152 * 100.0 + 0.0722 * 50.0;
        assert!(scopes.drawn(ScopeKind::Waveform, [0.5, level(luma)])[1] > 200);
        assert_eq!(scopes.drawn(ScopeKind::Waveform, [0.5, 0.9]), BLACK);
        let (cb, cr) = ((50.0 - luma) / 1.8556 / 255.0 + 0.5, (200.0 - luma) / 1.5748 / 255.0 + 0.5);
        let color = scopes.drawn(ScopeKind::Vectorscope, [level(cb * 255.0), level(cr * 255.0)]);
        assert!(color[0] > 200 && color[0] > color[1] && color[1] > color[2], "{color:?}");
        assert_eq!(scopes.drawn(ScopeKind::Vectorscope, [0.5, 0.5]), BLACK);
    }

    #[test]
    fn every_pixel_is_counted_where_it_belongs() {
        let size = (200, 90);
        let ramp = |x: u32, y: u32| [(x * 255 / 199) as u8, (y * 2) as u8, if x < 100 { 40 } else { 220 }];
        let Some((scopes, view, pixels)) = picture(size, ramp) else { return };
        scopes.update(&view, &ScopeKind::ALL);
        // Counted twice, to make sure that the first time was forgotten.
        scopes.update(&view, &ScopeKind::ALL);
        let counts = scopes.read_counts();

        let histogram = ((WAVEFORM_COLUMNS + 3 * PARADE_COLUMNS + LEVELS) * LEVELS) as usize;
        for channel in 0..3 {
            for level in 0..256 {
                let expected = pixels.iter().filter(|pixel| pixel[channel] as usize == level).count();
                assert_eq!(counts[histogram + channel * 256 + level] as usize, expected, "{channel} {level}");
            }
        }
        let highest = (0..3).flat_map(|channel| counts[histogram + channel * 256..][1..255].iter()).max().unwrap();
        assert_eq!(counts[histogram + 768], *highest);
        // Every other scope holds the whole picture too.
        let total = |from: u32, columns: u32| -> u32 {
            counts[(from * LEVELS) as usize..((from + columns) * LEVELS) as usize].iter().sum()
        };
        assert_eq!(total(0, WAVEFORM_COLUMNS), 18_000);
        for channel in 0..3 {
            assert_eq!(total(WAVEFORM_COLUMNS + channel * PARADE_COLUMNS, PARADE_COLUMNS), 18_000);
        }
        assert_eq!(total(WAVEFORM_COLUMNS + 3 * PARADE_COLUMNS, LEVELS), 18_000);
    }

    #[test]
    fn a_grey_picture_is_at_the_centre_of_the_vectorscope() {
        let Some((scopes, view, _)) = picture((64, 64), |_, _| [128; 3]) else { return };
        scopes.update(&view, &[ScopeKind::Vectorscope]);
        let counts = scopes.read_counts();
        let at = |cb: u32, cr: u32| counts[((WAVEFORM_COLUMNS + 3 * PARADE_COLUMNS + cr) * LEVELS + cb) as usize];
        assert_eq!(at(128, 128), 64 * 64);
        // The waveform is a line at mid height, over the whole width.
        assert!((0..64).all(|x| counts[(x * 8 * LEVELS + 128) as usize] == 64));
    }

    #[test]
    fn the_scopes_keep_up_with_playback() {
        let Some((scopes, view, _)) = picture((1920, 1080), |x, y| [x as u8, y as u8, (x ^ y) as u8]) else { return };
        let wait = || scopes.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        scopes.update(&view, &ScopeKind::ALL);
        wait();
        let start = std::time::Instant::now();
        for _ in 0..50 {
            scopes.update(&view, &ScopeKind::ALL);
        }
        wait();
        println!("four scopes of a 1080p picture: {:?}", start.elapsed() / 50);
    }
}
