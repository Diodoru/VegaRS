//! Thumbnails as egui textures.
//!
//! The media layer extracts thumbnails in the background
//! ([`vegars_media::ThumbnailCache`]); this module uploads each one to the
//! GPU once and hands out its texture.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use egui::{pos2, Color32, ColorImage, Painter, Rect, TextureHandle, TextureOptions};
use vegars_core::Time;
use vegars_media::thumbnails::ThumbnailKey;
use vegars_media::ThumbnailCache;

/// Textures kept before the whole set is dropped and rebuilt on demand.
const MAX_TEXTURES: usize = 900;

#[derive(Default)]
pub struct Thumbnails {
    cache: ThumbnailCache,
    textures: RefCell<HashMap<ThumbnailKey, TextureHandle>>,
}

impl Thumbnails {
    /// Function called when a thumbnail becomes ready, typically a repaint request.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        self.cache.set_waker(waker);
    }

    /// Try the thumbnails that could not be extracted again.
    pub fn retry_failed(&self) {
        self.cache.retry_failed();
    }

    /// Texture of the thumbnail of `path` at `time`, once it is ready.
    /// Until then its extraction is queued and `None` is returned.
    /// `turns` is that of the media in the project, `None` for a file on its own.
    pub fn texture(&self, ctx: &egui::Context, path: &Path, time: Time, turns: Option<u8>) -> Option<TextureHandle> {
        let key = ThumbnailKey::new(path, time, turns);
        if let Some(texture) = self.textures.borrow().get(&key) {
            return Some(texture.clone());
        }
        let image = self.cache.get(key.clone())?;
        let size = [image.width as usize, image.height as usize];
        let pixels = ColorImage::from_rgba_unmultiplied(size, &image.pixels);
        let texture = ctx.load_texture(
            format!("thumbnail:{}:{}:{turns:?}", path.display(), key.millis),
            pixels,
            TextureOptions::LINEAR,
        );
        let mut textures = self.textures.borrow_mut();
        if textures.len() >= MAX_TEXTURES {
            textures.clear();
        }
        textures.insert(key, texture.clone());
        Some(texture)
    }
}

/// Texture coordinates showing the centre of a `texture_aspect` picture
/// cropped to `target_aspect` (width / height), without distortion.
pub fn cover_uv(texture_aspect: f32, target_aspect: f32) -> Rect {
    if texture_aspect > target_aspect {
        let visible = target_aspect / texture_aspect;
        Rect::from_min_max(pos2(0.5 - visible / 2.0, 0.0), pos2(0.5 + visible / 2.0, 1.0))
    } else {
        let visible = texture_aspect / target_aspect;
        Rect::from_min_max(pos2(0.0, 0.5 - visible / 2.0), pos2(1.0, 0.5 + visible / 2.0))
    }
}

/// The largest rectangle of `aspect` (width / height) centred in `area`.
pub fn fit_rect(area: Rect, aspect: f32) -> Rect {
    let size = if area.width() / area.height().max(1.0) > aspect {
        egui::vec2(area.height() * aspect, area.height())
    } else {
        egui::vec2(area.width(), area.width() / aspect.max(0.01))
    };
    Rect::from_center_size(area.center(), size)
}

/// Paint `texture` filling `rect`, cropped rather than stretched.
pub fn paint_cover(painter: &Painter, texture: &TextureHandle, rect: Rect) {
    let size = texture.resolution_vec2();
    let uv = cover_uv(size.x / size.y.max(1.0), rect.width() / rect.height().max(1.0));
    painter.image(texture.id(), rect, uv, Color32::WHITE);
}

/// Paint `texture` entirely, as large as fits in `area`.
pub fn paint_fit(painter: &Painter, texture: &TextureHandle, area: Rect) {
    let size = texture.resolution_vec2();
    let rect = fit_rect(area, size.x / size.y.max(1.0));
    painter.image(texture.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crops_the_longer_dimension() {
        // A 16:9 picture in a square: the sides are cut.
        let uv = cover_uv(16.0 / 9.0, 1.0);
        assert!((uv.width() - 9.0 / 16.0).abs() < 1e-6);
        assert_eq!((uv.top(), uv.bottom()), (0.0, 1.0));
        assert!((uv.center().x - 0.5).abs() < 1e-6);
        // A square picture in a 2:1 frame: top and bottom are cut.
        let uv = cover_uv(1.0, 2.0);
        assert_eq!((uv.left(), uv.right(), uv.height()), (0.0, 1.0, 0.5));
        // Same shape: everything is shown.
        assert_eq!(cover_uv(1.5, 1.5), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)));
    }

    #[test]
    fn fit_keeps_the_aspect_inside_the_area() {
        let area = Rect::from_min_size(pos2(10.0, 10.0), egui::vec2(200.0, 100.0));
        let wide = fit_rect(area, 4.0);
        assert_eq!((wide.width(), wide.height()), (200.0, 50.0));
        let tall = fit_rect(area, 0.5);
        assert_eq!((tall.width(), tall.height()), (50.0, 100.0));
        assert_eq!(tall.center(), area.center());
    }
}
