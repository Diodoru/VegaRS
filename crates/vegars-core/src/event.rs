//! Events: the clips placed on a track ("events" in Vegas terminology).

use serde::{Deserialize, Serialize};

use crate::envelope::{self, EnvelopePoint};
use crate::fade::Fade;
use crate::fx::{FxKey, VideoFx};
use crate::ids::{EventId, GroupId, MediaId};
use crate::keyframe;
use crate::media::AudioSource;
use crate::time::Time;
use crate::transform::{Transform2D, TransformKey};
use crate::transition::Transition;
use crate::velocity;

/// Slowest and fastest playback rates reachable by time-stretching.
pub const MIN_RATE: f64 = 0.25;
pub const MAX_RATE: f64 = 4.0;

/// Which channels of its sound an event plays. A voice recorded on one side only
/// is heard on both once that side is chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Channels {
    /// Each on its side, as in the file.
    #[default]
    Both,
    /// The left one, on both sides.
    Left,
    /// The right one, on both sides.
    Right,
}

impl Channels {
    /// What is heard of a stereo frame.
    pub fn of(self, [left, right]: [f32; 2]) -> [f32; 2] {
        match self {
            Channels::Both => [left, right],
            Channels::Left => [left; 2],
            Channels::Right => [right; 2],
        }
    }
}

/// What is needed to create an event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventSpec {
    pub name: String,
    /// Source media; `None` for generated/placeholder events.
    pub media: Option<MediaId>,
    pub start: Time,
    pub length: Time,
    /// Position in the source media shown at the event start.
    pub source_offset: Time,
}

/// How the lines of a title sit on its anchor point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextAlign {
    Left,
    #[default]
    Center,
    Right,
}

/// Look of a title beyond its size and colour.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextStyle {
    /// Font file; `None` for the bundled font.
    pub font: Option<std::path::PathBuf>,
    pub align: TextAlign,
    /// Thickness of the outline, as a fraction of the text height; 0 for none.
    pub outline_width: f32,
    pub outline_color: [u8; 4],
    /// Offset of the drop shadow, as a fraction of the text height.
    pub shadow_offset: [f32; 2],
    /// Opacity of the drop shadow; 0 for none.
    pub shadow_opacity: f32,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font: None,
            align: TextAlign::Center,
            outline_width: 0.0,
            outline_color: [0, 0, 0, 255],
            shadow_offset: [0.06, 0.06],
            shadow_opacity: 0.0,
        }
    }
}

/// What an event shows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum EventContent {
    /// The media referenced by [`Event::media`] (or a placeholder without one).
    #[default]
    Media,
    /// Adjustment event: shows nothing itself, but its effects apply to
    /// everything composited below it for its duration.
    Adjustment,
    /// Generated media: a solid RGBA colour.
    SolidColor { color: [u8; 4] },
    /// Generated media: a title.
    Text {
        text: String,
        /// Text height as a fraction of the frame height.
        size: f32,
        color: [u8; 4],
        /// Anchor of the text in the frame, from `[0, 0]` (top left) to `[1, 1]`.
        position: [f32; 2],
        /// Font, alignment, outline and shadow. Titles saved before these
        /// existed load with the plain style.
        #[serde(default)]
        style: TextStyle,
    },
}

impl EventContent {
    pub fn default_solid_color() -> Self {
        EventContent::SolidColor { color: [0x2E, 0x6F, 0xD0, 0xFF] }
    }

    pub fn default_text() -> Self {
        EventContent::Text {
            text: "Titre".to_owned(),
            size: 0.12,
            color: [0xFF; 4],
            position: [0.5, 0.5],
            style: TextStyle::default(),
        }
    }

    /// The look of a subtitle, without text: small and outlined, at the bottom
    /// of a frame of the given aspect ratio.
    pub fn subtitle(frame_aspect: f32) -> Self {
        EventContent::Text {
            text: String::new(),
            // The size is a fraction of the height: a tall and narrow frame
            // needs a smaller one for the lines to fit.
            size: 0.055 * frame_aspect.clamp(0.3, 1.0),
            color: [0xFF; 4],
            position: [0.5, 0.88],
            style: TextStyle { outline_width: 0.08, ..TextStyle::default() },
        }
    }

    /// Whether the event is generated rather than read from a media file.
    pub fn is_generated(&self) -> bool {
        !matches!(self, EventContent::Media)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: EventId,
    pub name: String,
    pub media: Option<MediaId>,
    /// Which audio stream of the media an audio event plays (see
    /// [`AudioSource::stream`]); `None` for the main one.
    #[serde(default)]
    pub audio_stream: Option<usize>,
    /// Which channels of it an audio event plays.
    #[serde(default)]
    pub channels: Channels,
    /// An audio event that is not heard, on a track that is.
    #[serde(default)]
    pub muted: bool,
    /// Timeline position of the event start.
    pub start: Time,
    /// Timeline duration (always > 0).
    pub length: Time,
    /// Position in the source media shown at the event start.
    pub source_offset: Time,
    /// Playback rate: source seconds consumed per timeline second.
    pub rate: f64,
    pub fade_in: Fade,
    pub fade_out: Fade,
    /// Event level: opacity for video, linear gain for audio. Used when the
    /// event has no envelope points.
    pub gain: f32,
    /// Level keyframes, with times relative to the event start. When not
    /// empty they define the level instead of `gain`.
    #[serde(default)]
    pub envelope: Vec<EnvelopePoint>,
    pub group: Option<GroupId>,
    /// Play the covered source range backwards.
    #[serde(default)]
    pub reversed: bool,
    #[serde(default)]
    pub content: EventContent,
    /// Video effects of the event (colour grading, blur).
    #[serde(default)]
    pub fx: VideoFx,
    /// Effect keyframes, sorted, with times from the event start. When not
    /// empty they animate the effects instead of `fx`.
    #[serde(default)]
    pub fx_keys: Vec<FxKey>,
    /// Keep the pitch of the sound when the event is time-stretched, instead
    /// of letting it rise or fall with the speed.
    #[serde(default = "yes")]
    pub preserve_pitch: bool,
    /// Pan/crop: position, zoom and rotation of the picture in the frame.
    #[serde(default)]
    pub transform: Transform2D,
    /// Pan/crop keyframes, sorted, with times from the event start. When not
    /// empty they animate the pan/crop instead of `transform`.
    #[serde(default)]
    pub transform_keys: Vec<TransformKey>,
    /// How this event replaces the one it overlaps at its start; `None` for
    /// a plain crossfade. Kept while nothing overlaps.
    #[serde(default)]
    pub transition: Option<Transition>,
    /// Velocity keyframes of a video event, sorted, with times from the event
    /// start: they multiply its rate. Those outside the event still count. See
    /// [`crate::velocity`].
    #[serde(default)]
    pub velocity: Vec<EnvelopePoint>,
}

fn yes() -> bool {
    true
}

impl Event {
    pub fn new(id: EventId, spec: EventSpec) -> Self {
        Self {
            id,
            name: spec.name,
            media: spec.media,
            audio_stream: None,
            channels: Channels::default(),
            muted: false,
            start: spec.start,
            length: spec.length,
            source_offset: spec.source_offset,
            rate: 1.0,
            fade_in: Fade::default(),
            fade_out: Fade::default(),
            gain: 1.0,
            envelope: Vec::new(),
            group: None,
            reversed: false,
            content: EventContent::Media,
            fx: VideoFx::default(),
            fx_keys: Vec::new(),
            preserve_pitch: true,
            transform: Transform2D::default(),
            transform_keys: Vec::new(),
            transition: None,
            velocity: Vec::new(),
        }
    }

    /// The sound of the event, when it has a media.
    pub fn audio_source(&self) -> Option<AudioSource> {
        self.media.map(|media| AudioSource { media, stream: self.audio_stream })
    }

    /// Exclusive end position on the timeline.
    pub fn end(&self) -> Time {
        self.start + self.length
    }

    /// Whether `time` falls inside the event (`start <= time < end`).
    pub fn contains(&self, time: Time) -> bool {
        self.start <= time && time < self.end()
    }

    /// Source media position displayed at timeline position `time`.
    ///
    /// `source_offset` is always the lowest source position the event covers:
    /// a reversed event starts at the far end of its range and walks back to it.
    /// With velocity keyframes, it is the position shown at the start instead,
    /// or, for a reversed event, that shown at the end at a constant speed.
    pub fn source_time_at(&self, time: Time) -> Time {
        if !self.velocity.is_empty() {
            return (self.source_offset + self.travel(time - self.start)).max(Time::ZERO);
        }
        let elapsed = if self.reversed { self.end() - time } else { time - self.start };
        self.source_offset + elapsed.scale(self.rate)
    }

    /// Position in the source of the picture shown at timeline position `time`.
    ///
    /// Going backwards, a frame is shown from its end to its start: at the
    /// position where one starts and the other ends, it is the latter.
    pub fn picture_time_at(&self, time: Time) -> Time {
        // Under a microsecond, but more than what is forgiven to a position that
        // falls right before a frame.
        const INSIDE: Time = Time::from_ticks(500);
        let source = self.source_time_at(time);
        if self.is_backwards_at(time) {
            (source - INSIDE).max(Time::ZERO)
        } else {
            source
        }
    }

    /// Source between `source_offset` and what is shown `elapsed` after the
    /// start of the event, with its velocity keyframes.
    fn travel(&self, elapsed: Time) -> Time {
        let forward = Time::from_secs_f64(velocity::travelled(&self.velocity, Time::ZERO, elapsed));
        let shown = if self.reversed { self.length - forward } else { forward };
        shown.scale(self.rate)
    }

    /// Speed of the event at timeline position `time`, before its rate: 1
    /// without keyframes.
    pub fn velocity_at(&self, time: Time) -> f32 {
        envelope::value_at(&self.velocity, time - self.start).unwrap_or(1.0)
    }

    /// Whether the source goes backwards at timeline position `time`.
    pub fn is_backwards_at(&self, time: Time) -> bool {
        self.reversed != (self.velocity_at(time) < 0.0)
    }

    /// Furthest the event goes in its source, from `source_offset`.
    pub(crate) fn source_reach(&self) -> Time {
        if self.velocity.is_empty() {
            return self.source_span();
        }
        // The turning points are where the velocity crosses zero: looking
        // closely enough is as good as solving each curve.
        const STEPS: i64 = 256;
        let at = |step: i64| self.travel(Time::from_ticks(self.length.ticks() * step / STEPS));
        (0..=STEPS).map(at).max().unwrap_or(Time::ZERO).max(Time::ZERO)
    }

    /// Move the origin of the source so that the picture stays the same at
    /// every instant once the first `delta` of the event is gone.
    pub(crate) fn skip_source(&mut self, delta: Time) {
        let forward = if self.velocity.is_empty() {
            delta
        } else {
            Time::from_secs_f64(velocity::travelled(&self.velocity, Time::ZERO, delta))
        };
        let skipped = if self.reversed { delta - forward } else { forward };
        self.source_offset += skipped.scale(self.rate);
    }

    /// Start at `start`, before its end, what is left of the event showing the same
    /// thing at the same time.
    pub(crate) fn cut_start(&mut self, start: Time) {
        let delta = start - self.start;
        self.skip_source(delta);
        self.slice_envelope(delta, self.length);
        self.length -= delta;
        self.start = start;
        self.clamp_fades();
    }

    /// Duration of source media covered by the event at a constant speed.
    pub fn source_span(&self) -> Time {
        self.length.scale(self.rate)
    }

    /// Gain contributed by the event's own fade handles at `time`
    /// (crossfades are handled separately, see [`crate::crossfade`]).
    pub fn fade_gain_at(&self, time: Time) -> f32 {
        if !self.contains(time) {
            return 0.0;
        }
        self.fade_in.gain(time - self.start) * self.fade_out.gain(self.end() - time)
    }

    /// Level of the event at timeline position `time`: its envelope if it has
    /// one, its flat gain otherwise. Fades and crossfades come on top.
    pub fn level_at(&self, time: Time) -> f32 {
        envelope::value_at(&self.envelope, time - self.start).unwrap_or(self.gain)
    }

    /// Keep the part of the envelope between two offsets from the event
    /// start, which becomes the new time origin.
    pub(crate) fn slice_envelope(&mut self, from: Time, to: Time) {
        self.envelope = envelope::slice(&self.envelope, from, to);
        // Keyframes keep their place on the timeline: only their origin moves.
        // Those now outside the event still shape the motion inside it.
        for key in &mut self.transform_keys {
            key.time -= from;
        }
        for key in &mut self.fx_keys {
            key.time -= from;
        }
        for point in &mut self.velocity {
            point.time -= from;
        }
    }

    /// Stretch the envelope and the keyframes in time along with the event.
    pub(crate) fn scale_envelope(&mut self, factor: f64) {
        for point in &mut self.envelope {
            point.time = point.time.scale(factor);
        }
        for key in &mut self.transform_keys {
            key.time = key.time.scale(factor);
        }
        for key in &mut self.fx_keys {
            key.time = key.time.scale(factor);
        }
        for point in &mut self.velocity {
            point.time = point.time.scale(factor);
        }
    }

    /// Pan/crop of the event at timeline position `time`: animated by its
    /// keyframes if it has any, its fixed transform otherwise.
    pub fn transform_at(&self, time: Time) -> Transform2D {
        keyframe::value_at(&self.transform_keys, time - self.start).unwrap_or(self.transform)
    }

    /// Effects of the event at timeline position `time`: animated by its
    /// keyframes if it has any, its fixed effects otherwise.
    pub fn fx_at(&self, time: Time) -> VideoFx {
        keyframe::value_at(&self.fx_keys, time - self.start).unwrap_or(self.fx)
    }

    /// Keep both fades inside the event after a length change.
    pub(crate) fn clamp_fades(&mut self) {
        self.fade_in.length = self.fade_in.length.clamp(Time::ZERO, self.length);
        let room = self.length - self.fade_in.length;
        self.fade_out.length = self.fade_out.length.clamp(Time::ZERO, room);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::FrameRate;

    fn event(start: i64, length: i64) -> Event {
        Event::new(
            EventId(1),
            EventSpec {
                name: "clip".into(),
                media: None,
                start: Time::from_secs(start),
                length: Time::from_secs(length),
                source_offset: Time::from_secs(3),
            },
        )
    }

    #[test]
    fn bounds_are_half_open() {
        let e = event(10, 5);
        assert_eq!(e.end(), Time::from_secs(15));
        assert!(e.contains(Time::from_secs(10)));
        assert!(!e.contains(Time::from_secs(15)));
    }

    #[test]
    fn source_mapping_honours_rate() {
        let mut e = event(10, 5);
        assert_eq!(e.source_time_at(Time::from_secs(12)), Time::from_secs(5));
        e.rate = 2.0;
        assert_eq!(e.source_time_at(Time::from_secs(12)), Time::from_secs(7));
        assert_eq!(e.source_span(), Time::from_secs(10));
    }

    #[test]
    fn reversed_events_walk_the_source_backwards() {
        let mut e = event(10, 5);
        e.reversed = true;
        assert_eq!(e.source_time_at(Time::from_secs(10)), Time::from_secs(8));
        assert_eq!(e.source_time_at(Time::from_secs(14)), Time::from_secs(4));
        assert_eq!(e.source_span(), Time::from_secs(5));
    }

    #[test]
    fn a_clip_shows_the_same_frames_backwards() {
        for rate in FrameRate::STANDARD {
            let frames = |event: &Event| -> Vec<i64> {
                let picture = |index| event.picture_time_at(Time::from_frames(index, rate)).as_secs_f64();
                // As the videos are read.
                (0..50).map(|index| (picture(index) * rate.as_f64() + 1e-6).floor() as i64).collect()
            };
            let mut e = event(0, 1);
            (e.length, e.source_offset) = (Time::from_frames(50, rate), Time::from_frames(100, rate));
            assert_eq!(frames(&e), (100..150).collect::<Vec<_>>());
            e.reversed = true;
            assert_eq!(frames(&e), (100..150).rev().collect::<Vec<_>>(), "at {rate:?}");
            // By its velocity, from the end of the same part.
            (e.reversed, e.source_offset) = (false, Time::from_frames(150, rate));
            e.velocity = vec![EnvelopePoint { time: Time::ZERO, value: -1.0, curve: Default::default() }];
            assert_eq!(frames(&e), (100..150).rev().collect::<Vec<_>>(), "at {rate:?}");
        }
    }

    #[test]
    fn level_comes_from_the_envelope_when_there_is_one() {
        let mut e = event(10, 4);
        e.gain = 0.5;
        assert_eq!(e.level_at(Time::from_secs(11)), 0.5);

        let point = |secs, value| EnvelopePoint { time: Time::from_secs(secs), value, curve: Default::default() };
        e.envelope = vec![point(0, 1.0), point(4, 0.0)];
        assert_eq!(e.level_at(Time::from_secs(10)), 1.0);
        assert_eq!(e.level_at(Time::from_secs(12)), 0.5);
        assert_eq!(e.level_at(Time::from_secs(13)), 0.25);
    }

    #[test]
    fn titles_saved_without_a_style_load_with_the_plain_one() {
        let json = r#"{"Text":{"text":"Fin","size":0.1,"color":[255,255,255,255],"position":[0.5,0.5]}}"#;
        let EventContent::Text { text, style, .. } = serde_json::from_str::<EventContent>(json).unwrap() else {
            panic!("not a title");
        };
        assert_eq!((text.as_str(), style), ("Fin", TextStyle::default()));

        // A style round-trips, and a partial one is completed.
        let partial: TextStyle = serde_json::from_str(r#"{"align":"Right","outline_width":0.05}"#).unwrap();
        assert_eq!(partial, TextStyle { align: TextAlign::Right, outline_width: 0.05, ..Default::default() });
        let json = serde_json::to_string(&partial).unwrap();
        assert_eq!(serde_json::from_str::<TextStyle>(&json).unwrap(), partial);
    }

    #[test]
    fn fade_handles_shape_the_gain() {
        let mut e = event(0, 10);
        e.fade_in.length = Time::from_secs(2);
        e.fade_out.length = Time::from_secs(4);
        assert_eq!(e.fade_gain_at(Time::ZERO), 0.0);
        assert!((e.fade_gain_at(Time::from_secs(1)) - 0.5).abs() < 1e-6);
        assert_eq!(e.fade_gain_at(Time::from_secs(5)), 1.0);
        assert!((e.fade_gain_at(Time::from_secs(8)) - 0.5).abs() < 1e-6);
        assert_eq!(e.fade_gain_at(Time::from_secs(10)), 0.0);
    }
}
