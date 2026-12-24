//! The preview monitor's renderer: composites the project on the GPU and
//! exposes the result as an egui texture.
//!
//! The compositor shares the `wgpu` device of the window, so the finished
//! picture goes from the compositor to the screen without leaving the GPU.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui_wgpu::RenderState;
use eframe::wgpu;
use vegars_core::{turned_uv, Event, MediaId, Project, Time};
use vegars_media::{FrameCache, ProxyLibrary, VideoFrame};
use vegars_render::{build_scene, Compositor, FrameSource, ScopeKind, Scopes};

/// Smallest side of the rendered picture, in pixels.
const MIN_SIDE: u32 = 16;

/// Frames for the compositor, from the cache that follows the playhead.
struct CachedFrames<'a> {
    project: &'a Project,
    cache: &'a FrameCache,
    /// To read proxies rather than originals.
    proxies: Option<&'a ProxyLibrary>,
    reverse: bool,
}

/// The file to read for the preview of `original`: its proxy if there is one
/// ready, and readable.
fn preview_file(original: &Path, proxies: Option<&ProxyLibrary>, cache: &FrameCache) -> PathBuf {
    let proxy = proxies.and_then(|proxies| proxies.ready(original));
    proxy.filter(|proxy| !cache.has_failed(proxy)).unwrap_or_else(|| original.to_owned())
}

impl FrameSource for CachedFrames<'_> {
    fn frame(&mut self, media: MediaId, source: Time, reversed: bool) -> Option<Arc<VideoFrame>> {
        // Playing a reversed event backwards goes forward in its media.
        let file = preview_file(&self.project.media(media)?.path, self.proxies, self.cache);
        self.cache.frame(&file, source, self.reverse != reversed)
    }

    fn next_picture(&mut self) {
        self.cache.next_picture();
    }
}

/// Size to render at: the project frame scaled down to fit the monitor,
/// never scaled up, with even dimensions.
pub fn output_size(project: (u32, u32), available: (f32, f32)) -> (u32, u32) {
    let (width, height) = (project.0.max(1) as f32, project.1.max(1) as f32);
    let scale = (available.0 / width).min(available.1 / height).clamp(0.0, 1.0);
    let even = |value: f32| ((value.round() as u32).max(MIN_SIDE) / 2) * 2;
    (even(width * scale), even(height * scale))
}

pub struct PreviewRenderer {
    state: RenderState,
    compositor: Compositor,
    frames: FrameCache,
    /// Draw the project without its effects.
    pub without_effects: bool,
    texture: Option<egui::TextureId>,
    /// The video scopes and their textures, in the order of [`ScopeKind::ALL`];
    /// made the first time they are shown.
    scopes: Option<(Scopes, [egui::TextureId; 4])>,
}

impl PreviewRenderer {
    /// A renderer drawing with the device of the window.
    pub fn new(state: &RenderState) -> Self {
        let compositor = Compositor::new(state.device.clone(), state.queue.clone());
        Self {
            state: state.clone(),
            compositor,
            frames: FrameCache::default(),
            without_effects: false,
            texture: None,
            scopes: None,
        }
    }

    /// A renderer for another monitor of the same window.
    pub fn another(&self) -> Self {
        Self::new(&self.state)
    }

    /// The device and queue of the window, for work that shares them (export).
    pub fn gpu(&self) -> (wgpu::Device, wgpu::Queue) {
        (self.state.device.clone(), self.state.queue.clone())
    }

    /// GPU back-ends decoding the media of `project`, without duplicates.
    pub fn decoders(&self, project: &Project) -> Vec<&'static str> {
        let mut names: Vec<&'static str> =
            project.media.iter().filter_map(|media| self.frames.hardware(&media.path)).collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// Function called when decoded frames arrive, typically a repaint request.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        self.frames.set_waker(waker);
    }

    /// Try the media that could not be opened again.
    pub fn retry_failed(&mut self) {
        self.frames.retry_failed();
        self.compositor.retry_failed();
    }

    /// The colour of the media of `event` at a position of its picture, from
    /// `[0, 0]` to `[1, 1]`, before any effect. It is that of a few pixels, for
    /// the noise not to matter. `None` out of the picture.
    pub fn color_at(
        &self,
        project: &Project,
        proxies: Option<&ProxyLibrary>,
        event: &Event,
        time: Time,
        [u, v]: [f32; 2],
    ) -> Option<[f32; 3]> {
        const AROUND: i64 = 3;
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return None;
        }
        let media = project.media(event.media?)?;
        let [u, v] = turned_uv(media.video?.turns, [u, v]);
        let file = preview_file(&media.path, proxies, &self.frames);
        let frame = self.frames.frame(&file, event.picture_time_at(time), false)?;
        let (x, y) = ((u * frame.width as f32) as i64, (v * frame.height as f32) as i64);
        let mut sum = [0.0; 3];
        for (dx, dy) in (-AROUND..=AROUND).flat_map(|dy| (-AROUND..=AROUND).map(move |dx| (dx, dy))) {
            let pixel = frame.rgba_at((x + dx).max(0) as u32, (y + dy).max(0) as u32);
            sum.iter_mut().zip(pixel).for_each(|(sum, channel)| *sum += channel);
        }
        Some(sum.map(|channel| channel / ((2 * AROUND + 1) * (2 * AROUND + 1)) as f32))
    }

    /// Draw the scopes of `kinds` for the picture last rendered.
    pub fn update_scopes(&mut self, kinds: &[ScopeKind]) {
        let (scopes, _) = self.scopes.get_or_insert_with(|| {
            let scopes = Scopes::new(self.state.device.clone(), self.state.queue.clone());
            let mut renderer = self.state.renderer.write();
            let filter = wgpu::FilterMode::Linear;
            let mut register = |kind| renderer.register_native_texture(&self.state.device, scopes.view(kind), filter);
            let textures = ScopeKind::ALL.map(&mut register);
            drop(renderer);
            (scopes, textures)
        });
        if let Some(picture) = self.compositor.output_view() {
            scopes.update(picture, kinds);
        }
    }

    /// The drawing of a scope, once it was updated.
    pub fn scope(&self, kind: ScopeKind) -> Option<egui::TextureId> {
        self.scopes.as_ref().map(|(_, textures)| textures[kind as usize])
    }

    /// Composite `project` at `time` for a monitor of `available` physical
    /// pixels and return the texture to display. `reverse` tells which way
    /// playback is going, so that the right frames are decoded ahead. Videos
    /// are read from their proxy when `proxies` has it.
    pub fn render(
        &mut self,
        project: &Project,
        proxies: Option<&ProxyLibrary>,
        time: Time,
        reverse: bool,
        available: (f32, f32),
    ) -> Option<egui::TextureId> {
        let settings = project.settings;
        let size = output_size((settings.width, settings.height), available);
        let recreated = self.compositor.resize(size.0, size.1);
        self.compositor.set_shape(settings.width, settings.height);
        let scene = build_scene(project, time);
        let scene = if self.without_effects { scene.without_effects() } else { scene };
        self.compositor.follow_media(&project.media);
        let mut frames = CachedFrames { project, cache: &self.frames, proxies, reverse };
        self.compositor.render(&scene, &mut frames, size.1 as f32 / settings.height.max(1) as f32);

        let view = self.compositor.output_view()?;
        let mut renderer = self.state.renderer.write();
        let filter = wgpu::FilterMode::Linear;
        match self.texture {
            Some(id) if recreated => {
                renderer.update_egui_texture_from_wgpu_texture(&self.state.device, view, filter, id)
            }
            Some(_) => {}
            None => self.texture = Some(renderer.register_native_texture(&self.state.device, view, filter)),
        }
        self.texture
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_fits_the_monitor_without_being_enlarged() {
        // A monitor smaller than the project: scaled down, same shape.
        assert_eq!(output_size((1920, 1080), (960.0, 800.0)), (960, 540));
        assert_eq!(output_size((1920, 1080), (4000.0, 500.0)), (888, 500));
        // A monitor larger than the project: rendered at project size.
        assert_eq!(output_size((1280, 720), (3000.0, 2000.0)), (1280, 720));
        // Dimensions are even and never collapse.
        assert_eq!(output_size((1920, 1080), (333.0, 333.0)), (332, 186));
        assert_eq!(output_size((1920, 1080), (0.0, 0.0)), (16, 16));
    }
}
