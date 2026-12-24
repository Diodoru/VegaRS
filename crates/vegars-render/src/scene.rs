//! What to draw at one instant: the project flattened into tracks of layers.
//!
//! Building the scene is pure CPU work on the model, so the decisions that
//! matter (which events are visible, with which level, in which order) are
//! unit tested without a GPU. The compositor only executes it.

use std::path::PathBuf;

use vegars_core::{
    event_gain_at, ActiveTransition, BlendMode, Event, EventContent, MediaId, Project, TextStyle, Time, Track,
    TrackKind, Transform2D, Transition, VideoFx,
};

/// What a layer shows.
#[derive(Clone, Debug, PartialEq)]
pub enum LayerContent {
    /// A frame of a video or image file, at a position in that media.
    Media {
        media: MediaId,
        source: Time,
        /// The media goes backwards at that moment.
        reversed: bool,
        /// Quarter turns clockwise to give to the frame.
        turns: u8,
    },
    /// A flat RGBA colour (straight alpha, `0..=1`).
    Solid { color: [f32; 4] },
    /// A title.
    Text {
        text: String,
        /// Text height as a fraction of the frame height.
        size: f32,
        color: [u8; 4],
        /// Anchor of the text, from `[0, 0]` (top left) to `[1, 1]`.
        position: [f32; 2],
        style: TextStyle,
    },
}

/// One event at the instant of the scene.
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub content: LayerContent,
    /// Level of the event: envelope or gain, fades and crossfades.
    pub gain: f32,
    pub fx: VideoFx,
    /// The file of the LUT of `fx`.
    pub lut: Option<PathBuf>,
    pub transform: Transform2D,
}

/// An adjustment event: effects applied to everything composited below.
#[derive(Clone, Debug, PartialEq)]
pub struct Adjustment {
    pub fx: VideoFx,
    /// The file of the LUT of `fx`.
    pub lut: Option<PathBuf>,
    /// How much of the effect applies (level of the event times its track's).
    pub amount: f32,
}

/// Two layers, one taking the place of the other.
#[derive(Clone, Debug, PartialEq)]
pub struct TransitionScene {
    pub transition: Transition,
    /// From 0, only the outgoing layer, to 1, only the incoming one.
    pub progress: f32,
    pub outgoing: Layer,
    pub incoming: Layer,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackScene {
    /// Opacity of the track, with its envelope.
    pub level: f32,
    /// Applied to the tracks below, before this track's own layers.
    pub adjustments: Vec<Adjustment>,
    /// The layers of the track. Their gains add up: a crossfade is a weighted sum.
    pub layers: Vec<Layer>,
    /// Added to the layers.
    pub transition: Option<TransitionScene>,
    /// How the track is laid over those below.
    pub blend: BlendMode,
}

/// Tracks from the bottom one to the top one; tracks showing nothing are left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    pub tracks: Vec<TrackScene>,
}

impl Scene {
    /// The media it shows.
    pub fn media(&self) -> impl Iterator<Item = MediaId> + '_ {
        let sides = self.tracks.iter().filter_map(|track| track.transition.as_ref());
        let sides = sides.flat_map(|transition| [&transition.outgoing, &transition.incoming]);
        let layers = self.tracks.iter().flat_map(|track| &track.layers).chain(sides);
        layers.filter_map(|layer| match layer.content {
            LayerContent::Media { media, .. } => Some(media),
            _ => None,
        })
    }

    /// The scene before any effect: no grade, no LUT, no blur, no adjustment.
    /// Keys and masks stay, for they make the picture rather than its look.
    pub fn without_effects(mut self) -> Self {
        let strip = |layer: &mut Layer| {
            layer.fx = VideoFx { key: layer.fx.key, mask: layer.fx.mask, ..Default::default() };
            layer.lut = None;
        };
        for track in &mut self.tracks {
            track.adjustments.clear();
            track.layers.iter_mut().for_each(strip);
            if let Some(transition) = &mut track.transition {
                strip(&mut transition.outgoing);
                strip(&mut transition.incoming);
            }
        }
        self
    }
}

fn hash(mut value: u64) -> u64 {
    value ^= value >> 33;
    value = value.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    value ^= value >> 33;
    value = value.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    value ^ (value >> 33)
}

/// Stable identity of an event's content: its media when it has one, its
/// name otherwise. The two halves of a split share it.
pub fn content_seed(event: &Event) -> u64 {
    match event.media {
        Some(media) => hash(media.0),
        None => event.name.bytes().fold(0xCBF2_9CE4_8422_2325, |acc, byte| hash(acc ^ u64::from(byte))),
    }
}

/// Colour standing in for the picture of an event without media (`0..=1`).
pub fn placeholder_rgb(seed: u64) -> [f32; 3] {
    // HSV to RGB with saturation 0.55 and value 0.75.
    let hue = (seed % 360) as f32 / 60.0;
    let (value, chroma) = (0.75, 0.75 * 0.55);
    let x = chroma * (1.0 - (hue % 2.0 - 1.0).abs());
    let (r, g, b) = match hue as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let floor = value - chroma;
    [r + floor, g + floor, b + floor]
}

/// Video tracks that are shown once mute and solo are applied, top first.
fn visible_tracks(project: &Project) -> impl DoubleEndedIterator<Item = &Track> {
    let any_solo = project.tracks.iter().any(|track| track.kind == TrackKind::Video && track.solo);
    project
        .tracks
        .iter()
        .map(|track| track.as_ref())
        .filter(move |track| track.kind == TrackKind::Video && !track.mute && (!any_solo || track.solo))
}

/// The content of a media or generated event; `None` when it shows nothing.
fn layer_content(project: &Project, event: &Event, time: Time) -> Option<LayerContent> {
    Some(match &event.content {
        EventContent::Adjustment => return None,
        EventContent::SolidColor { color } => {
            LayerContent::Solid { color: color.map(|channel| f32::from(channel) / 255.0) }
        }
        EventContent::Text { text, size, color, position, style } => LayerContent::Text {
            text: text.clone(),
            size: *size,
            color: *color,
            position: *position,
            style: style.clone(),
        },
        EventContent::Media => match event.media {
            Some(media) => {
                // A media without picture (an audio file on a video track) shows nothing.
                let turns = project.media(media)?.video?.turns;
                let (source, reversed) = (event.picture_time_at(time), event.is_backwards_at(time));
                LayerContent::Media { media, source, reversed, turns }
            }
            None => {
                let [r, g, b] = placeholder_rgb(content_seed(event));
                LayerContent::Solid { color: [r, g, b, 1.0] }
            }
        },
    })
}

/// The file of the LUT `fx` uses.
fn lut_file(project: &Project, fx: &VideoFx) -> Option<PathBuf> {
    fx.lut.and_then(|lut| project.lut(lut.id)).map(|lut| lut.path.clone())
}

/// An event as a layer at `time`, `gain` being that of its fades and crossfades.
fn layer(project: &Project, event: &Event, time: Time, gain: f32) -> Option<Layer> {
    let content = layer_content(project, event, time)?;
    Some(Layer {
        content,
        gain: gain * event.level_at(time),
        lut: lut_file(project, &event.fx_at(time)),
        fx: event.fx_at(time),
        transform: event.transform_at(time),
    })
}

/// The transition under way on `track`, if any. Without a picture on both
/// sides there is nothing to do: the events simply crossfade.
fn transition(project: &Project, track: &Track, time: Time) -> Option<(ActiveTransition, TransitionScene)> {
    let active = track.transition_at(time)?;
    let side = |id, gain| layer(project, track.event(id)?, time, gain);
    let scene = TransitionScene {
        transition: active.transition,
        progress: active.progress,
        outgoing: side(active.outgoing, active.gains[0])?,
        incoming: side(active.incoming, active.gains[1])?,
    };
    Some((active, scene))
}

/// Flatten the video tracks of `project` at `time`.
pub fn build_scene(project: &Project, time: Time) -> Scene {
    let mut scene = Scene::default();
    for track in visible_tracks(project).rev() {
        let level = track.level_at(time).clamp(0.0, 1.0);
        let mut flattened = TrackScene { level, ..Default::default() };
        flattened.blend = track.blend;
        let (active, scene_of_transition) = transition(project, track, time).unzip();
        flattened.transition = scene_of_transition;
        let in_transition =
            |event: &Event| active.is_some_and(|active| [active.outgoing, active.incoming].contains(&event.id));
        for event in track.events_at(time).filter(|event| !in_transition(event)) {
            let gain = event_gain_at(track, event.id, time).unwrap_or(0.0) * event.level_at(time);
            if gain <= 0.0 {
                continue;
            }
            if event.content == EventContent::Adjustment {
                flattened.adjustments.push(Adjustment {
                    lut: lut_file(project, &event.fx_at(time)),
                    fx: event.fx_at(time),
                    amount: (gain * level).min(1.0),
                });
            } else if let Some(content) = layer_content(project, event, time) {
                flattened.layers.push(Layer {
                    content,
                    gain,
                    lut: lut_file(project, &event.fx_at(time)),
                    fx: event.fx_at(time),
                    transform: event.transform_at(time),
                });
            }
        }
        let shown = !flattened.layers.is_empty() || flattened.transition.is_some();
        if !flattened.adjustments.is_empty() || (shown && level > 0.0) {
            scene.tracks.push(flattened);
        }
    }
    scene
}

#[cfg(test)]
mod tests {
    use vegars_core::{ops, EventId, EventSpec, FrameRate, TrackId, VideoStreamInfo};

    use super::*;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    fn add(project: &mut Project, track: TrackId, name: &str, start: f64, length: f64) -> EventId {
        let spec = EventSpec {
            name: name.into(),
            media: None,
            start: secs(start),
            length: secs(length),
            source_offset: Time::ZERO,
        };
        project.add_event(track, spec).unwrap()
    }

    fn two_tracks() -> (Project, TrackId, TrackId) {
        let mut project = Project::new("scene");
        let upper = project.add_track(TrackKind::Video, "V1");
        let lower = project.add_track(TrackKind::Video, "V2");
        (project, upper, lower)
    }

    #[test]
    fn tracks_are_listed_from_the_bottom_up() {
        let (mut project, upper, lower) = two_tracks();
        add(&mut project, upper, "top", 0.0, 10.0);
        add(&mut project, lower, "bottom", 0.0, 10.0);
        project.track_mut(upper).unwrap().level = 0.25;

        let scene = build_scene(&project, secs(1.0));

        assert_eq!(scene.tracks.len(), 2);
        assert_eq!((scene.tracks[0].level, scene.tracks[1].level), (1.0, 0.25));
        let color = |track: &TrackScene| match &track.layers[0].content {
            LayerContent::Solid { color } => *color,
            other => panic!("unexpected content {other:?}"),
        };
        let [r, g, b] = placeholder_rgb(content_seed(project.all_events().find(|e| e.name == "bottom").unwrap()));
        assert_eq!(color(&scene.tracks[0]), [r, g, b, 1.0]);
        assert_ne!(color(&scene.tracks[0]), color(&scene.tracks[1]));
    }

    #[test]
    fn nothing_under_the_cursor_is_an_empty_scene() {
        let (mut project, upper, _) = two_tracks();
        add(&mut project, upper, "late", 5.0, 5.0);
        assert_eq!(build_scene(&project, secs(1.0)), Scene::default());
    }

    #[test]
    fn the_velocity_of_an_event_freezes_and_reverses_its_media() {
        let (mut project, upper, _) = two_tracks();
        let video = VideoStreamInfo { turns: 0, width: 640, height: 360, frame_rate: FrameRate::FPS_25 };
        let clip = project.add_media("clip.mp4", secs(60.0), Some(video), None);
        let id = add(&mut project, upper, "clip", 0.0, 10.0);
        (project.event_mut(id).unwrap().media, project.event_mut(id).unwrap().source_offset) = (Some(clip), secs(20.0));
        ops::velocity::add_velocity(&mut project, &[id]).unwrap();
        for (time, value) in [(2.0, 1.0), (3.0, 0.0), (5.0, 0.0), (6.0, -1.0)] {
            let point = vegars_core::EnvelopePoint { time: secs(time), value, curve: Default::default() };
            ops::velocity::set_velocity_point(&mut project, id, None, point).unwrap();
        }
        for (time, expected, backwards) in
            [(1.0, 21.0, false), (3.0, 22.5, false), (4.9, 22.5, false), (8.0, 20.0, true)]
        {
            let scene = build_scene(&project, secs(time));
            let LayerContent::Media { source, reversed, .. } = scene.tracks[0].layers[0].content else { panic!() };
            assert!((source.as_secs_f64() - expected).abs() < 1e-6, "at {time}: {source:?}");
            assert_eq!(reversed, backwards, "at {time}");
        }
    }

    #[test]
    fn a_clip_shows_the_same_frames_backwards() {
        for rate in FrameRate::STANDARD {
            let (mut project, upper, _) = two_tracks();
            let video = VideoStreamInfo { turns: 0, width: 640, height: 360, frame_rate: rate };
            let clip = project.add_media("clip.mp4", secs(60.0), Some(video), None);
            let id = add(&mut project, upper, "clip", 0.0, 1.0);
            let event = project.event_mut(id).unwrap();
            (event.media, event.length, event.source_offset) =
                (Some(clip), Time::from_frames(50, rate), Time::from_frames(100, rate));
            let frames = |project: &Project| -> Vec<i64> {
                let shown = |index| {
                    let scene = build_scene(project, Time::from_frames(index, rate));
                    let LayerContent::Media { source, .. } = scene.tracks[0].layers[0].content else { panic!() };
                    // As the videos are read.
                    (source.as_secs_f64() * rate.as_f64() + 1e-6).floor() as i64
                };
                (0..50).map(shown).collect()
            };
            assert_eq!(frames(&project), (100..150).collect::<Vec<_>>());
            ops::reverse_events(&mut project, &[id]).unwrap();
            assert_eq!(frames(&project), (100..150).rev().collect::<Vec<_>>(), "at {rate:?}");
            // By its velocity rather than by its direction, from the end of the same part.
            let event = project.event_mut(id).unwrap();
            (event.reversed, event.source_offset) = (false, Time::from_frames(150, rate));
            ops::velocity::add_velocity(&mut project, &[id]).unwrap();
            ops::velocity::offset_velocity(&mut project, id, -2.0).unwrap();
            assert_eq!(frames(&project), (100..150).rev().collect::<Vec<_>>(), "at {rate:?}");
        }
    }

    #[test]
    fn a_transition_takes_its_two_events_out_of_the_layers() {
        let (mut project, upper, _) = two_tracks();
        add(&mut project, upper, "a", 0.0, 10.0);
        let b = add(&mut project, upper, "b", 8.0, 10.0);
        let push = Transition { kind: vegars_core::TransitionKind::Push, direction: Default::default() };
        ops::transition::set_transition(&mut project, &[b], Some(push)).unwrap();
        ops::set_event_gain(&mut project, &[b], 0.5).unwrap();
        ops::transition::set_track_blend(&mut project, upper, BlendMode::Screen).unwrap();

        let scene = build_scene(&project, secs(8.5));
        let track = &scene.tracks[0];
        assert!(track.layers.is_empty() && track.blend == BlendMode::Screen);
        let transition = track.transition.as_ref().unwrap();
        assert_eq!((transition.transition, transition.progress), (push, 0.25));
        assert_eq!((transition.outgoing.gain, transition.incoming.gain), (1.0, 0.5));
        assert_ne!(transition.outgoing.content, transition.incoming.content);
        // Elsewhere, a layer like any other.
        let after = build_scene(&project, secs(12.0));
        assert_eq!((after.tracks[0].layers.len(), &after.tracks[0].transition), (1, &None));
    }

    #[test]
    fn a_crossfade_is_two_layers_with_complementary_gains() {
        let (mut project, upper, _) = two_tracks();
        let a = add(&mut project, upper, "a", 0.0, 10.0);
        add(&mut project, upper, "b", 8.0, 10.0);
        ops::set_event_gain(&mut project, &[a], 0.5).unwrap();

        let scene = build_scene(&project, secs(8.5));

        let gains: Vec<f32> = scene.tracks[0].layers.iter().map(|layer| layer.gain).collect();
        assert_eq!(gains.len(), 2);
        assert!((gains[0] - 0.375).abs() < 1e-5 && (gains[1] - 0.25).abs() < 1e-5);
    }

    #[test]
    fn mute_solo_and_zero_level_hide_tracks() {
        let (mut project, upper, lower) = two_tracks();
        add(&mut project, upper, "top", 0.0, 10.0);
        add(&mut project, lower, "bottom", 0.0, 10.0);

        project.track_mut(upper).unwrap().mute = true;
        assert_eq!(build_scene(&project, secs(1.0)).tracks.len(), 1);
        project.track_mut(upper).unwrap().mute = false;
        project.track_mut(upper).unwrap().solo = true;
        let scene = build_scene(&project, secs(1.0));
        assert_eq!(scene.tracks.len(), 1);
        project.track_mut(upper).unwrap().level = 0.0;
        assert!(build_scene(&project, secs(1.0)).tracks.is_empty());
    }

    #[test]
    fn adjustment_events_become_adjustments_scaled_by_their_levels() {
        let (mut project, upper, lower) = two_tracks();
        add(&mut project, lower, "bottom", 0.0, 10.0);
        let fx = VideoFx { saturation: 0.0, ..Default::default() };
        let id =
            ops::insert_generated(&mut project, upper, "nb", secs(2.0), secs(4.0), EventContent::Adjustment).unwrap();
        ops::set_event_fx(&mut project, &[id], fx).unwrap();
        ops::set_fade_in(&mut project, id, secs(2.0)).unwrap();
        project.track_mut(upper).unwrap().level = 0.5;

        let scene = build_scene(&project, secs(3.0));

        assert_eq!(scene.tracks.len(), 2);
        assert!(scene.tracks[1].layers.is_empty());
        assert_eq!(scene.tracks[1].adjustments, vec![Adjustment { fx, lut: None, amount: 0.25 }]);
        // Outside the adjustment event only the lower track remains.
        assert_eq!(build_scene(&project, secs(8.0)).tracks.len(), 1);
    }

    #[test]
    fn generated_media_and_effects_are_carried_by_the_layers() {
        let (mut project, upper, _) = two_tracks();
        let solid = EventContent::SolidColor { color: [255, 0, 0, 128] };
        let id = ops::insert_generated(&mut project, upper, "rouge", secs(0.0), secs(5.0), solid).unwrap();
        let fx = VideoFx { exposure: 1.0, blur: 4.0, ..Default::default() };
        let transform = Transform2D { scale: [0.5, 0.5], ..Default::default() };
        ops::set_event_fx(&mut project, &[id], fx).unwrap();
        ops::set_event_transform(&mut project, &[id], transform).unwrap();
        ops::insert_generated(&mut project, upper, "titre", secs(6.0), secs(2.0), EventContent::default_text())
            .unwrap();

        let layer = build_scene(&project, secs(1.0)).tracks[0].layers[0].clone();
        assert_eq!(layer.content, LayerContent::Solid { color: [1.0, 0.0, 0.0, 128.0 / 255.0] });
        assert_eq!((layer.fx, layer.transform, layer.gain), (fx, transform, 1.0));

        let title = build_scene(&project, secs(7.0)).tracks[0].layers[0].clone();
        assert!(matches!(title.content, LayerContent::Text { ref text, .. } if text == "Titre"));
    }

    #[test]
    fn media_events_point_into_their_source_and_audio_media_show_nothing() {
        let (mut project, upper, _) = two_tracks();
        let video = Some(VideoStreamInfo { turns: 0, width: 1920, height: 1080, frame_rate: FrameRate::FPS_25 });
        let clip = project.add_media("clip.mp4", secs(60.0), video, None);
        let sound = project.add_media("music.wav", secs(60.0), None, None);
        let id = add(&mut project, upper, "clip", 10.0, 10.0);
        {
            let event = project.event_mut(id).unwrap();
            event.media = Some(clip);
            event.source_offset = secs(5.0);
            event.rate = 2.0;
        }

        let scene = build_scene(&project, secs(12.0));
        assert_eq!(
            scene.tracks[0].layers[0].content,
            LayerContent::Media { media: clip, source: secs(9.0), reversed: false, turns: 0 }
        );

        project.event_mut(id).unwrap().media = Some(sound);
        assert!(build_scene(&project, secs(12.0)).tracks.is_empty());
    }

    #[test]
    fn placeholder_colours_are_stable_and_in_range() {
        for seed in [0, 59, 60, 123, 299, 359, 100_000] {
            let rgb = placeholder_rgb(seed);
            assert!(rgb.iter().all(|channel| (0.3..=0.76).contains(channel)), "{rgb:?}");
            assert_eq!(rgb, placeholder_rgb(seed));
        }
        assert_ne!(placeholder_rgb(10), placeholder_rgb(200));
    }

    #[test]
    fn the_opacity_envelope_of_a_track_applies_on_top_of_its_level() {
        use vegars_core::{EnvelopeKind, EnvelopePoint};
        let mut project = Project::new("opacity");
        let track = project.add_track(TrackKind::Video, "V1");
        let blue = EventContent::SolidColor { color: [0, 0, 255, 255] };
        vegars_core::ops::insert_generated(&mut project, track, "bleu", Time::ZERO, Time::from_secs(10), blue).unwrap();
        project.track_mut(track).unwrap().level = 0.5;
        vegars_core::ops::add_track_envelope(&mut project, track, EnvelopeKind::Opacity).unwrap();
        let point = EnvelopePoint { time: Time::from_secs(10), value: 0.0, curve: Default::default() };
        let kind = EnvelopeKind::Opacity;
        vegars_core::ops::set_track_envelope_point(&mut project, track, kind, None, point).unwrap();
        assert_eq!(build_scene(&project, Time::ZERO).tracks[0].level, 0.5);
        assert_eq!(build_scene(&project, Time::from_secs(5)).tracks[0].level, 0.25);
    }

    #[test]
    fn a_scene_without_effects_keeps_its_keys_and_masks() {
        let mut project = Project::new("test");
        let tracks = ["Réglages", "V"].map(|name| project.add_track(TrackKind::Video, name));
        let content = EventContent::Adjustment;
        ops::insert_generated(&mut project, tracks[0], "r", Time::ZERO, secs(5.0), content).unwrap();
        let content = EventContent::default_solid_color();
        let id = ops::insert_generated(&mut project, tracks[1], "c", Time::ZERO, secs(5.0), content).unwrap();
        let mut kept = VideoFx::default();
        (kept.key.enabled, kept.mask.shape) = (true, vegars_core::MaskShape::Ellipse);
        let lut = Some(vegars_core::LutUse { id: project.add_lut("a.cube".into()), amount: 1.0 });
        project.event_mut(id).unwrap().fx = VideoFx { exposure: 1.0, blur: 5.0, lut, ..kept };
        let scene = build_scene(&project, secs(1.0));
        assert!(scene.tracks[0].layers[0].lut.is_some() && !scene.tracks[1].adjustments.is_empty());
        let bare = scene.clone().without_effects();
        assert_eq!((bare.tracks[0].layers[0].fx, &bare.tracks[0].layers[0].lut), (kept, &None));
        assert!(bare.tracks[1].adjustments.is_empty());
        assert_eq!(bare.tracks[0].layers[0].content, scene.tracks[0].layers[0].content);
    }
}
