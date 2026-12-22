//! Pictures brought back from the GPU for the video encoder.
//!
//! Waiting for each picture before drawing the next one would leave the GPU
//! idle most of the time. A few copies are in flight instead: the encoder
//! gets a picture while the following ones are being drawn.

use std::collections::VecDeque;

use vegars_media::Nv12Picture;

use crate::compositor::Compositor;

/// Pictures drawn ahead of the one being encoded.
const IN_FLIGHT: usize = 3;

/// Where the two planes are in the buffers.
#[derive(Clone, Copy)]
struct Layout {
    width: u32,
    height: u32,
    /// Bytes per row, the same for both planes.
    row: u32,
}

impl Layout {
    fn new((width, height): (u32, u32)) -> Self {
        // Rows of a texture-to-buffer copy must be aligned.
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        Self { width, height, row: width.div_ceil(alignment) * alignment }
    }

    fn chroma_offset(&self) -> u64 {
        u64::from(self.row) * u64::from(self.height)
    }

    fn size(&self) -> u64 {
        self.chroma_offset() + u64::from(self.row) * u64::from(self.height / 2)
    }
}

/// A queue of pictures on their way from a [`Compositor`] to an encoder.
pub struct Nv12Readback {
    device: wgpu::Device,
    queue: wgpu::Queue,
    layout: Layout,
    /// Pictures being copied, oldest first.
    pending: VecDeque<(wgpu::Buffer, wgpu::SubmissionIndex)>,
    free: Vec<wgpu::Buffer>,
}

impl Nv12Readback {
    /// A queue for pictures of `size`, which must be even.
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, size: (u32, u32)) -> Self {
        Self { device, queue, layout: Layout::new(size), pending: VecDeque::new(), free: Vec::new() }
    }

    /// Whether the oldest picture should be taken before adding another.
    pub fn is_full(&self) -> bool {
        self.pending.len() >= IN_FLIGHT
    }

    /// Start bringing back the picture `compositor` has just drawn.
    pub fn push(&mut self, compositor: &mut Compositor) {
        let Layout { width, height, row } = self.layout;
        debug_assert_eq!(compositor.size(), (width, height));
        let Some((luma, chroma)) = compositor.convert_to_nv12() else { return };
        let buffer = self.free.pop().unwrap_or_else(|| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vegars readback"),
                size: self.layout.size(),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        for (texture, offset, width, height) in
            [(luma, 0, width, height), (chroma, self.layout.chroma_offset(), width / 2, height / 2)]
        {
            encoder.copy_texture_to_buffer(
                texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset,
                        bytes_per_row: Some(row),
                        rows_per_image: Some(height),
                    },
                },
                wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            );
        }
        let submission = self.queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        self.pending.push_back((buffer, submission));
    }

    /// Wait for the oldest picture and give it to `read`. `None` when there
    /// is none left, or when the graphics device was lost.
    pub fn pop<R>(&mut self, read: impl FnOnce(Nv12Picture<'_>) -> R) -> Option<R> {
        let (buffer, submission) = self.pending.pop_front()?;
        let done = wgpu::PollType::Wait { submission_index: Some(submission), timeout: None };
        self.device.poll(done).ok()?;
        let result = {
            let mapped = buffer.slice(..).get_mapped_range().ok()?;
            let (luma, chroma) = mapped.split_at(self.layout.chroma_offset() as usize);
            let stride = self.layout.row as usize;
            read(Nv12Picture { width: self.layout.width, height: self.layout.height, luma, chroma, stride })
        };
        buffer.unmap();
        self.free.push(buffer);
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::{MediaId, Time, Transform2D, VideoFx};
    use vegars_media::color::rgba_to_yuv420;
    use vegars_media::{ColorMatrix, VideoFrame};

    use super::*;
    use crate::compositor::FrameSource;
    use crate::scene::{Layer, LayerContent, Scene, TrackScene};
    use crate::testutil::device;

    struct NoFrames;

    impl FrameSource for NoFrames {
        fn frame(&mut self, _: MediaId, _: Time, _: bool) -> Option<std::sync::Arc<VideoFrame>> {
            None
        }
    }

    /// A background with a smaller, turned rectangle over it.
    fn scene(background: [f32; 3], shape: [f32; 3]) -> Scene {
        let layer = |[r, g, b]: [f32; 3], transform| Layer {
            content: LayerContent::Solid { color: [r, g, b, 1.0] },
            gain: 1.0,
            fx: VideoFx::default(),
            lut: None,
            transform,
        };
        let turned = Transform2D { scale: [0.5, 0.5], rotation: 30.0, ..Default::default() };
        let track = |layer| TrackScene { level: 1.0, layers: vec![layer], ..Default::default() };
        Scene { tracks: vec![track(layer(background, Transform2D::default())), track(layer(shape, turned))] }
    }

    /// The planes without row padding: luma, then Cb and Cr.
    fn planes(picture: Nv12Picture<'_>) -> [Vec<u8>; 3] {
        let (width, height) = (picture.width as usize, picture.height as usize);
        let luma = picture.luma.chunks(picture.stride).take(height).flat_map(|row| &row[..width]).copied().collect();
        let chroma: Vec<u8> =
            picture.chroma.chunks(picture.stride).take(height / 2).flat_map(|row| &row[..width]).copied().collect();
        let channel = |offset: usize| chroma.iter().skip(offset).step_by(2).copied().collect();
        [luma, channel(0), channel(1)]
    }

    #[test]
    fn the_gpu_converts_like_the_reference() {
        let Some((device, queue)) = device() else { return };
        // A width that needs row padding, with chroma at half size.
        let (width, height) = (322, 182);
        let mut compositor = Compositor::new(device.clone(), queue.clone());
        compositor.resize(width, height);
        let mut readback = Nv12Readback::new(device, queue, (width, height));
        for (background, shape) in
            [([0.9, 0.2, 0.1], [0.1, 0.7, 0.9]), ([0.0; 3], [1.0; 3]), ([0.2, 0.9, 0.3], [0.5; 3])]
        {
            compositor.render(&scene(background, shape), &mut NoFrames, 1.0);
            readback.push(&mut compositor);
            let actual = readback.pop(planes).unwrap();
            let expected = rgba_to_yuv420(&compositor.read_pixels(), width, height, ColorMatrix::Bt709).unwrap();
            for (plane, (actual, expected)) in actual.iter().zip(&expected).enumerate() {
                assert_eq!(actual.len(), expected.len());
                let worst = actual.iter().zip(expected).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                assert!(worst <= 1, "plane {plane} is off by {worst}");
            }
        }
    }

    #[test]
    fn pictures_come_back_in_the_order_they_were_drawn() {
        let Some((device, queue)) = device() else { return };
        let mut compositor = Compositor::new(device.clone(), queue.clone());
        compositor.resize(64, 36);
        let mut readback = Nv12Readback::new(device, queue, (64, 36));
        let mut lumas = Vec::new();
        for index in 0..10 {
            let grey = [index as f32 / 10.0; 3];
            compositor.render(&scene(grey, grey), &mut NoFrames, 1.0);
            if readback.is_full() {
                lumas.extend(readback.pop(|picture| picture.luma[0]));
            }
            readback.push(&mut compositor);
        }
        while let Some(luma) = readback.pop(|picture| picture.luma[0]) {
            lumas.push(luma);
        }
        assert_eq!(lumas.len(), 10);
        assert!(lumas.is_sorted_by(|a, b| a < b), "{lumas:?}");
        // The buffers are used again rather than created for each picture.
        assert_eq!(readback.free.len(), IN_FLIGHT);
    }
}
