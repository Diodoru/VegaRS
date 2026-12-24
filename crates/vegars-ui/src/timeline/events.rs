//! Painting of the lanes and their events: body, placeholder thumbnails and
//! waveforms, fade handles and automatic crossfades.

use egui::{pos2, Align2, Color32, FontId, Painter, Pos2, Rect, Stroke, StrokeKind};
use vegars_core::{
    Channels, Event, EventContent, EventId, FadeCurve, OverlapKind, Project, Time, Track, TrackKind, TrackOverlaps,
};

use std::sync::{Arc, RwLock};

use vegars_media::{Peaks, PCM_RATE};

use super::envelope::{self, TITLE_HEIGHT};
use super::hit::{draw_order, Hit, Zone};
use super::layout::Layout;
use super::view::TimelineView;
use crate::placeholder;
use crate::theme;

pub fn paint_lanes(painter: &Painter, layout: &Layout, view: &TimelineView, project: &Project) {
    let painter = painter.with_clip_rect(layout.tracks);
    painter.rect_filled(layout.tracks, 0.0, theme::TIMELINE_BG);
    for index in 0..project.tracks.len() {
        painter.rect_filled(layout.lane(view, index), 0.0, theme::LANE);
    }
}

/// What decides how the events are drawn, besides the project itself.
#[derive(Clone, Copy)]
pub struct EventsDisplay<'a> {
    pub is_selected: &'a dyn Fn(EventId) -> bool,
    /// Event zone under the pointer.
    pub hover: Option<Hit>,
    /// Draw the level envelopes.
    pub envelopes: bool,
    /// Waveform peaks of the media of an event, when it is imported.
    pub peaks_for: &'a dyn Fn(&Event) -> Option<SharedPeaks>,
    /// Thumbnail of the media of an event at a source position, once extracted.
    pub thumbnail_for: &'a dyn Fn(&Event, Time) -> Option<egui::TextureHandle>,
    /// Whether the file of the media of an event is missing.
    pub is_offline: &'a dyn Fn(&Event) -> bool,
}

pub fn paint_events(
    painter: &Painter,
    layout: &Layout,
    view: &TimelineView,
    project: &Project,
    display: EventsDisplay<'_>,
) {
    let EventsDisplay { is_selected, hover, envelopes, peaks_for, thumbnail_for, is_offline } = display;
    let clip = layout.tracks;
    let painter = painter.with_clip_rect(clip);
    for (index, track) in project.tracks.iter().enumerate() {
        if !layout.lane(view, index).intersects(clip) {
            continue;
        }
        let overlaps = track.overlaps_by_event();
        for event in draw_order(track) {
            let rect = layout.event_rect(view, index, event);
            if rect.right() < clip.left() || rect.left() > clip.right() {
                continue;
            }
            let hovered = hover.filter(|hit| hit.event == event.id).map(|hit| hit.zone);
            let peaks = (track.kind == TrackKind::Audio).then(|| peaks_for(event)).flatten();
            let content = EventContentSources { peaks, overlaps: &overlaps, thumbnail_for, offline: is_offline(event) };
            paint_event(&painter, layout, view, track, event, rect, is_selected(event.id), hovered, content);
        }
        paint_crossfades(&painter, layout, view, index, track);
        if envelopes {
            for event in draw_order(track) {
                let rect = layout.event_rect(view, index, event);
                if rect.right() >= clip.left() && rect.left() <= clip.right() {
                    let hovered = hover.filter(|hit| hit.event == event.id).map(|hit| hit.zone);
                    paint_envelope(&painter, layout, view, track, event, rect, hovered);
                    super::velocity::paint(&painter, layout, view, event, rect, hovered);
                }
            }
        }
    }
}

pub fn event_color(track: &Track) -> Color32 {
    let base = match track.kind {
        TrackKind::Video => theme::VIDEO_EVENT,
        TrackKind::Audio => theme::AUDIO_EVENT,
    };
    if track.mute {
        theme::mix(base, theme::LANE, 0.6)
    } else {
        base
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_event(
    painter: &Painter,
    layout: &Layout,
    view: &TimelineView,
    track: &Track,
    event: &Event,
    rect: Rect,
    selected: bool,
    hovered: Option<Zone>,
    sources: EventContentSources<'_>,
) {
    let EventContentSources { peaks, overlaps, thumbnail_for, offline } = sources;
    let base = match event.content {
        EventContent::Adjustment if track.mute => theme::mix(theme::ADJUSTMENT, theme::LANE, 0.6),
        EventContent::Adjustment => theme::ADJUSTMENT,
        _ if event.muted && !track.mute => theme::mix(event_color(track), theme::LANE, 0.6),
        _ => event_color(track),
    };
    let visible = rect.intersect(layout.tracks);
    let painter = painter.with_clip_rect(visible);
    painter.rect_filled(rect, 3.0, theme::shade(base, 0.55));

    let content = Rect::from_min_max(pos2(rect.left(), rect.top() + TITLE_HEIGHT), rect.max);
    match (&event.content, track.kind) {
        (EventContent::Adjustment, _) => paint_hatching(&painter, content.intersect(visible), base),
        (EventContent::SolidColor { color: [r, g, b, a] }, _) => {
            painter.rect_filled(content.shrink(2.0), 2.0, Color32::from_rgba_unmultiplied(*r, *g, *b, *a));
        }
        (EventContent::Text { text, color: [r, g, b, _], .. }, _) => {
            painter.with_clip_rect(content.intersect(visible)).text(
                pos2(content.left().max(visible.left()) + 6.0, content.center().y),
                Align2::LEFT_CENTER,
                text,
                FontId::proportional((content.height() * 0.45).clamp(9.0, 22.0)),
                Color32::from_rgb(*r, *g, *b),
            );
        }
        // Neither a picture nor a waveform, which would look like the real ones.
        (EventContent::Media, _) if offline => {
            painter.with_clip_rect(content.intersect(visible)).text(
                // Below the middle, where the envelope of a sound runs.
                pos2(content.left().max(visible.left()) + 6.0, content.top() + content.height() * 0.75),
                Align2::LEFT_CENTER,
                "Média hors ligne",
                FontId::proportional(11.0),
                theme::METER_HIGH,
            );
        }
        (EventContent::Media, TrackKind::Video) => {
            let strip = Filmstrip { layout, view, event, content, visible };
            if !strip.paint(&painter, thumbnail_for) {
                paint_thumbnails(&painter, layout, view, event, content, visible);
            }
        }
        (EventContent::Media, TrackKind::Audio) => {
            // Real peaks once the media is imported; the placeholder otherwise.
            match peaks.as_ref().and_then(|peaks| peaks.read().ok()) {
                Some(peaks) => paint_peaks(&painter, layout, view, overlaps, event, content, visible, base, &peaks),
                None => paint_waveform(&painter, layout, view, event, content, visible, base),
            }
        }
    }

    let title = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + TITLE_HEIGHT));
    painter.rect_filled(title, 3.0, base);
    let name = event_title(event);
    painter.text(
        pos2(rect.left().max(visible.left()) + 5.0, title.center().y),
        Align2::LEFT_CENTER,
        name,
        FontId::proportional(10.5),
        Color32::WHITE,
    );

    if track.kind == TrackKind::Video && event.content != EventContent::Adjustment {
        if let Some(button) = pan_crop_button(rect) {
            // Highlighted when the event is panned, zoomed or rotated.
            let untouched = event.transform.is_identity() && event.transform_keys.is_empty();
            let color = if untouched { Color32::from_white_alpha(170) } else { theme::SNAP };
            crate::icons::paint(&painter, button, crate::icons::Icon::Transform, color);
        }
    }

    // Pan/crop keyframes, along the bottom of the event.
    for key in &event.transform_keys {
        let x = layout.time_to_x(view, event.start + key.time);
        if x >= rect.left() && x <= rect.right() {
            crate::icons::paint_diamond(&painter, pos2(x, rect.bottom() - 6.0), 4.0, theme::SNAP);
        }
    }

    paint_fade(&painter, rect, view.duration_of(1.0), event.fade_in.length, event.fade_in.curve, true);
    paint_fade(&painter, rect, view.duration_of(1.0), event.fade_out.length, event.fade_out.curve, false);

    let (stroke, kind) = if selected {
        (Stroke::new(2.0, theme::ACCENT), StrokeKind::Inside)
    } else {
        (Stroke::new(1.0, theme::shade(base, 0.35)), StrokeKind::Inside)
    };
    painter.rect_stroke(rect, 3.0, stroke, kind);

    match hovered {
        Some(Zone::FadeIn) => paint_handle(&painter, layout, view, rect, event.start + event.fade_in.length, true),
        Some(Zone::FadeOut) => paint_handle(&painter, layout, view, rect, event.end() - event.fade_out.length, false),
        _ => {}
    }
}

/// Narrowest event that shows its pan/crop button.
const PAN_CROP_MIN_WIDTH: f32 = 70.0;

/// Where the pan/crop button of a video event sits: at the right of its
/// title strip. `None` when the event is too narrow to show it.
pub fn pan_crop_button(event_rect: Rect) -> Option<Rect> {
    (event_rect.width() >= PAN_CROP_MIN_WIDTH).then(|| {
        Rect::from_min_max(
            pos2(event_rect.right() - 18.0, event_rect.top() + 1.0),
            pos2(event_rect.right() - 4.0, event_rect.top() + TITLE_HEIGHT - 1.0),
        )
    })
}

/// Title of an event: its name, followed by its speed, its direction and what is
/// heard of it when they are not the normal ones.
pub fn event_title(event: &Event) -> String {
    let mut title = event.name.clone();
    if (event.rate - 1.0).abs() > 1e-9 {
        title.push_str(&format!("  ({:.2}x)", event.rate));
    }
    if event.reversed {
        title.push_str("  (inversé)");
    }
    match event.channels {
        Channels::Both => {}
        Channels::Left => title.push_str("  (canal gauche)"),
        Channels::Right => title.push_str("  (canal droit)"),
    }
    if event.muted {
        title.push_str("  (muet)");
    }
    title
}

/// Diagonal hatching that sets adjustment events apart from media.
fn paint_hatching(painter: &Painter, area: Rect, color: Color32) {
    if !area.is_positive() {
        return;
    }
    const SPACING: f32 = 9.0;
    let painter = painter.with_clip_rect(area);
    let stroke = Stroke::new(1.0, theme::shade(color, 1.25));
    let mut x = area.left() - area.height();
    while x < area.right() {
        painter.line_segment([pos2(x, area.bottom()), pos2(x + area.height(), area.top())], stroke);
        x += SPACING;
    }
}

/// Level line of an event with its keyframes.
fn paint_envelope(
    painter: &Painter,
    layout: &Layout,
    view: &TimelineView,
    track: &Track,
    event: &Event,
    rect: Rect,
    hovered: Option<Zone>,
) {
    let area = envelope::area(rect);
    if area.height() < 6.0 || rect.width() < 4.0 {
        return;
    }
    let painter = painter.with_clip_rect(rect.intersect(layout.tracks));
    let max_level = track.kind.max_level();
    let on_line = matches!(hovered, Some(Zone::EnvelopeLine));
    let stroke = Stroke::new(if on_line { 2.5 } else { 1.5 }, theme::ENVELOPE);
    painter.line(envelope::line(layout, view, event, area, max_level), stroke);
    for (index, point) in envelope::point_positions(layout, view, event, area, max_level).into_iter().enumerate() {
        let hot = hovered == Some(Zone::EnvelopePoint(index));
        let half = if hot { 5.0 } else { 3.5 };
        let square = Rect::from_center_size(point, egui::vec2(half * 2.0, half * 2.0));
        painter.rect_filled(square, 1.0, if hot { theme::SNAP } else { theme::ENVELOPE });
        painter.rect_stroke(square, 1.0, Stroke::new(1.0, Color32::BLACK), StrokeKind::Outside);
    }
}

/// Where the real content of an event comes from, when its media is imported.
#[derive(Clone)]
struct EventContentSources<'a> {
    peaks: Option<SharedPeaks>,
    /// Those of the track of the event.
    overlaps: &'a TrackOverlaps,
    thumbnail_for: &'a dyn Fn(&Event, Time) -> Option<egui::TextureHandle>,
    /// The file of the media is missing.
    offline: bool,
}

/// Durations (seconds of source) a filmstrip thumbnail can stand for.
const FILMSTRIP_STEPS: [f64; 14] =
    [0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0];
/// Narrowest tile worth drawing a picture in.
const FILMSTRIP_MIN_TILE: f32 = 28.0;

/// Source interval between two different thumbnails of a filmstrip: the
/// smallest "round" duration that is not shorter than what one tile covers.
/// Rounding to such steps lets nearby zoom levels share their thumbnails.
pub fn filmstrip_step(tile_source_seconds: f64) -> Time {
    let step = FILMSTRIP_STEPS.iter().copied().find(|step| *step >= tile_source_seconds);
    Time::from_secs_f64(step.unwrap_or(FILMSTRIP_STEPS[FILMSTRIP_STEPS.len() - 1]))
}

/// `source` rounded down to a multiple of `step`.
pub fn filmstrip_time(source: Time, step: Time) -> Time {
    Time::from_ticks(source.ticks().max(0).div_euclid(step.ticks().max(1)) * step.ticks().max(1))
}

/// Row of thumbnails across a video event.
struct Filmstrip<'a> {
    layout: &'a Layout,
    view: &'a TimelineView,
    event: &'a Event,
    content: Rect,
    visible: Rect,
}

impl Filmstrip<'_> {
    /// Paint the strip. Returns `false` when there is nothing to show (no
    /// imported media, or tiles too narrow at this zoom), so that the caller
    /// falls back to the placeholder.
    fn paint(&self, painter: &Painter, thumbnail_for: &dyn Fn(&Event, Time) -> Option<egui::TextureHandle>) -> bool {
        let Filmstrip { layout, view, event, content, visible } = *self;
        let tile_height = content.height() - 4.0;
        if content.width() < FILMSTRIP_MIN_TILE {
            // Not even asked for: there can be thousands of them.
            return false;
        }
        // The poster tells the shape of the pictures, and whether there are any.
        let Some(poster) = thumbnail_for(event, filmstrip_time(event.source_offset, Time::from_secs(1))) else {
            return false;
        };
        let size = poster.resolution_vec2();
        let tile_width = (tile_height * size.x / size.y.max(1.0)).max(1.0);
        if tile_height < 12.0 || tile_width < FILMSTRIP_MIN_TILE {
            return false;
        }
        let tile_source = view.duration_of(tile_width).as_secs_f64() * event.rate;
        let step = filmstrip_step(tile_source);
        painter.rect_filled(content, 0.0, Color32::from_gray(18));

        let first = ((visible.left() - content.left()) / tile_width).floor().max(0.0) as usize;
        for index in first.. {
            let left = content.left() + index as f32 * tile_width;
            if left > content.right().min(visible.right()) {
                break;
            }
            let rect = Rect::from_min_size(pos2(left, content.top() + 2.0), egui::vec2(tile_width - 1.0, tile_height));
            let source = filmstrip_time(event.source_time_at(layout.x_to_time(view, left)), step);
            if let Some(texture) = thumbnail_for(event, source) {
                let clipped = painter.with_clip_rect(rect.intersect(content).intersect(visible));
                crate::thumbs::paint_cover(&clipped, &texture, rect);
            }
        }
        true
    }
}

/// Coloured tiles standing in for thumbnails. Tiles follow the source time,
/// so trimming slides them and stretching resizes them.
fn paint_thumbnails(
    painter: &Painter,
    layout: &Layout,
    view: &TimelineView,
    event: &Event,
    content: Rect,
    visible: Rect,
) {
    const TILE_SOURCE_SECONDS: f64 = 2.0;
    let seed = placeholder::content_seed(event);
    let tile = Time::from_secs_f64(TILE_SOURCE_SECONDS);
    let tile_on_timeline = tile.scale(1.0 / event.rate);
    if view.time_to_x(tile_on_timeline) - view.time_to_x(Time::ZERO) < 3.0 {
        painter.rect_filled(content, 0.0, theme::shade(placeholder::picture_color(seed), 0.7));
        return;
    }
    let first = event.source_offset.ticks().div_euclid(tile.ticks());
    for index in first.. {
        let source_start = Time::from_ticks(index * tile.ticks());
        let start = event.start + (source_start - event.source_offset).scale(1.0 / event.rate);
        let left = layout.time_to_x(view, start);
        if left > content.right().min(visible.right()) {
            break;
        }
        let right = layout.time_to_x(view, start + tile_on_timeline);
        if right < visible.left() {
            continue;
        }
        let rect = Rect::from_min_max(pos2(left + 1.0, content.top() + 2.0), pos2(right - 1.0, content.bottom() - 2.0));
        let color = placeholder::picture_color(seed.wrapping_add(index.unsigned_abs().wrapping_mul(47)));
        painter.rect_filled(rect.intersect(content), 2.0, theme::shade(color, 0.75));
    }
}

/// Waveform peaks of an imported media, shared with the decoding thread.
pub type SharedPeaks = Arc<RwLock<Peaks>>;

/// Minimum and maximum of the source audio that `event` plays between the
/// timeline positions `from` and `to`, whatever its speed and direction.
pub fn waveform_column(peaks: &Peaks, event: &Event, from: Time, to: Time) -> Option<(f32, f32)> {
    let frame = |time: Time| event.source_time_at(time).as_secs_f64() * f64::from(PCM_RATE);
    let (a, b) = (frame(from), frame(to));
    peaks.range(a.min(b), a.max(b))
}

/// Waveform of an imported media. It is scaled by the level of the event
/// (gain or envelope, fades and crossfades), so what is drawn is what will
/// be heard; the part that is not decoded yet is left empty.
#[allow(clippy::too_many_arguments)]
fn paint_peaks(
    painter: &Painter,
    layout: &Layout,
    view: &TimelineView,
    overlaps: &TrackOverlaps,
    event: &Event,
    content: Rect,
    visible: Rect,
    base: Color32,
    peaks: &Peaks,
) {
    /// The level changes slowly compared to a pixel: refresh it every few columns.
    const LEVEL_EVERY: usize = 6;
    let color = theme::shade(base, 1.45);
    let centre = content.center().y;
    let half = (content.height() / 2.0 - 2.0).max(1.0);
    let end = content.right().min(visible.right());
    let mut x = content.left().max(visible.left()).floor();
    let mut level = 0.0;
    let mut column = 0;
    while x < end {
        let (from, to) = (layout.x_to_time(view, x), layout.x_to_time(view, x + 1.0));
        if column % LEVEL_EVERY == 0 {
            level = overlaps.gain_at(event, from) * event.level_at(from);
        }
        if let Some((min, max)) = waveform_column(peaks, event, from, to) {
            let top = centre - (max * level).clamp(-1.0, 1.0) * half;
            let bottom = centre - (min * level).clamp(-1.0, 1.0) * half;
            painter.vline(x + 0.5, top..=bottom.max(top + 1.0), Stroke::new(1.0, color));
        }
        x += 1.0;
        column += 1;
    }
}

/// Placeholder waveform, sampled in source time.
fn paint_waveform(
    painter: &Painter,
    layout: &Layout,
    view: &TimelineView,
    event: &Event,
    content: Rect,
    visible: Rect,
    base: Color32,
) {
    let seed = placeholder::content_seed(event);
    let color = theme::shade(base, 1.45);
    let centre = content.center().y;
    let half = (content.height() / 2.0 - 2.0).max(1.0);
    let mut x = content.left().max(visible.left()).floor();
    let end = content.right().min(visible.right());
    while x < end {
        let source = event.source_time_at(layout.x_to_time(view, x));
        let height = placeholder::amplitude(seed, source) * half;
        painter.vline(x + 0.5, centre - height..=centre + height, Stroke::new(1.0, color));
        x += 2.0;
    }
}

/// Darkened area and curve of a fade at one end of an event.
fn paint_fade(painter: &Painter, rect: Rect, time_per_pixel: Time, length: Time, curve: FadeCurve, fade_in: bool) {
    if length <= Time::ZERO || time_per_pixel <= Time::ZERO {
        return;
    }
    let width = (length.ratio(time_per_pixel) as f32).min(rect.width());
    if width < 1.0 {
        return;
    }
    let zone = if fade_in {
        Rect::from_min_max(rect.min, pos2(rect.left() + width, rect.bottom()))
    } else {
        Rect::from_min_max(pos2(rect.right() - width, rect.top()), rect.max)
    };
    // Shade what the fade removes: the area between the top edge and the curve.
    let points = curve_points(zone, curve, fade_in);
    let shade = Color32::from_black_alpha(150);
    let mut mesh = egui::Mesh::default();
    for (index, point) in points.iter().enumerate() {
        mesh.colored_vertex(pos2(point.x, zone.top()), shade);
        mesh.colored_vertex(*point, shade);
        if index > 0 {
            let base = index as u32 * 2;
            mesh.add_triangle(base - 2, base - 1, base);
            mesh.add_triangle(base - 1, base, base + 1);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
    painter.line(points, Stroke::new(1.5, Color32::WHITE));
}

/// Polyline of a fade curve across `zone`, rising for a fade-in.
pub fn curve_points(zone: Rect, curve: FadeCurve, rising: bool) -> Vec<Pos2> {
    const STEPS: usize = 24;
    (0..=STEPS)
        .map(|step| {
            let progress = step as f32 / STEPS as f32;
            let gain = curve.eval(if rising { progress } else { 1.0 - progress });
            pos2(zone.left() + zone.width() * progress, zone.bottom() - zone.height() * gain)
        })
        .collect()
}

/// Automatic crossfades: the overlap zone with both curves crossing.
fn paint_crossfades(painter: &Painter, layout: &Layout, view: &TimelineView, index: usize, track: &Track) {
    let lane = layout.lane(view, index);
    for overlap in track.overlaps().into_iter().filter(|o| o.kind == OverlapKind::Crossfade) {
        let (Some(outgoing), Some(incoming)) = (track.event(overlap.outgoing), track.event(overlap.incoming)) else {
            continue;
        };
        let zone = Rect::from_min_max(
            pos2(layout.time_to_x(view, overlap.start), lane.top() + 1.0),
            pos2(layout.time_to_x(view, overlap.end), lane.bottom() - 1.0),
        );
        if zone.right() < layout.tracks.left() || zone.left() > layout.tracks.right() {
            continue;
        }
        painter.rect_filled(zone, 0.0, theme::shade(event_color(track), 0.3));
        painter.rect_stroke(zone, 0.0, Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.8)), StrokeKind::Inside);
        painter.line(
            curve_points(zone, outgoing.fade_out.curve, false),
            Stroke::new(1.5, Color32::from_rgb(0xFF, 0xB8, 0x6B)),
        );
        painter.line(curve_points(zone, incoming.fade_in.curve, true), Stroke::new(1.5, Color32::WHITE));
        super::mixing::paint_name(painter, zone, track, overlap.incoming);
    }
}

/// Small grip drawn on the fade handle under the pointer.
fn paint_handle(painter: &Painter, layout: &Layout, view: &TimelineView, rect: Rect, at: Time, fade_in: bool) {
    let x = layout.time_to_x(view, at).clamp(rect.left(), rect.right());
    let direction = if fade_in { 1.0 } else { -1.0 };
    painter.add(egui::Shape::convex_polygon(
        vec![pos2(x, rect.top()), pos2(x + 10.0 * direction, rect.top()), pos2(x, rect.top() + 10.0)],
        theme::SNAP,
        Stroke::new(1.0, Color32::BLACK),
    ));
}

#[cfg(test)]
mod tests {
    use egui::vec2;

    use super::*;

    #[test]
    fn titles_mention_speed_and_direction() {
        use vegars_core::EventSpec;
        let spec = EventSpec {
            name: "Clip".into(),
            media: None,
            start: Time::ZERO,
            length: Time::from_secs(1),
            source_offset: Time::ZERO,
        };
        let mut event = Event::new(EventId(1), spec);
        assert_eq!(event_title(&event), "Clip");
        event.rate = 2.0;
        event.reversed = true;
        assert_eq!(event_title(&event), "Clip  (2.00x)  (inversé)");
        (event.rate, event.reversed, event.channels, event.muted) = (1.0, false, Channels::Left, true);
        assert_eq!(event_title(&event), "Clip  (canal gauche)  (muet)");
    }

    #[test]
    fn waveform_columns_follow_speed_offset_and_direction() {
        use vegars_core::EventSpec;
        // One second of silence, then one second at half scale.
        let rate = PCM_RATE as usize;
        let samples: Vec<i16> = (0..2 * rate).flat_map(|n| [if n >= rate { 16_384 } else { 0 }; 2]).collect();
        let peaks = Peaks::from_samples(&samples);
        let spec = EventSpec {
            name: "clip".into(),
            media: None,
            start: Time::from_secs(10),
            length: Time::from_secs(2),
            source_offset: Time::ZERO,
        };
        let mut event = Event::new(EventId(1), spec);
        let column = |event: &Event, at: f64| {
            let from = Time::from_secs_f64(at);
            waveform_column(&peaks, event, from, from + Time::from_millis(20)).map(|(_, max)| max)
        };

        assert_eq!(column(&event, 10.5), Some(0.0));
        assert_eq!(column(&event, 11.5), Some(0.5));

        // At 2x the loud half is reached after half a second.
        event.rate = 2.0;
        assert_eq!(column(&event, 10.75), Some(0.5));
        event.rate = 1.0;

        // Slipped by one second, the event starts in the loud half and runs out of audio.
        event.source_offset = Time::from_secs(1);
        assert_eq!(column(&event, 10.5), Some(0.5));
        assert_eq!(column(&event, 11.5), None);
        event.source_offset = Time::ZERO;

        // Reversed, the loud half comes first.
        event.reversed = true;
        assert_eq!(column(&event, 10.5), Some(0.5));
        assert_eq!(column(&event, 11.5), Some(0.0));
    }

    #[test]
    fn filmstrip_thumbnails_snap_to_round_source_times() {
        let secs = Time::from_secs_f64;
        assert_eq!(filmstrip_step(0.03), secs(0.2));
        assert_eq!(filmstrip_step(0.7), secs(1.0));
        assert_eq!(filmstrip_step(1.0), secs(1.0));
        assert_eq!(filmstrip_step(7.0), secs(10.0));
        assert_eq!(filmstrip_step(1e9), secs(3600.0));

        assert_eq!(filmstrip_time(secs(7.9), secs(2.0)), secs(6.0));
        assert_eq!(filmstrip_time(secs(8.0), secs(2.0)), secs(8.0));
        assert_eq!(filmstrip_time(secs(-3.0), secs(2.0)), Time::ZERO);
    }

    #[test]
    fn the_pan_crop_button_sits_in_the_title_strip_of_wide_events() {
        let wide = Rect::from_min_size(pos2(100.0, 50.0), egui::vec2(200.0, 70.0));
        let button = pan_crop_button(wide).unwrap();
        assert!(wide.contains_rect(button));
        assert!(button.bottom() <= wide.top() + TITLE_HEIGHT && button.right() < wide.right());
        let narrow = Rect::from_min_size(pos2(100.0, 50.0), egui::vec2(40.0, 70.0));
        assert_eq!(pan_crop_button(narrow), None);
    }

    #[test]
    fn curve_points_span_the_zone() {
        let zone = Rect::from_min_size(pos2(100.0, 50.0), vec2(40.0, 20.0));
        let rising = curve_points(zone, FadeCurve::Linear, true);
        assert_eq!(rising.first(), Some(&pos2(100.0, 70.0)));
        assert_eq!(rising.last(), Some(&pos2(140.0, 50.0)));
        let falling = curve_points(zone, FadeCurve::Smooth, false);
        assert_eq!(falling.first(), Some(&pos2(100.0, 50.0)));
        assert_eq!(falling.last(), Some(&pos2(140.0, 70.0)));
    }
}
