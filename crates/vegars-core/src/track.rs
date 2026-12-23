//! Tracks: ordered containers of events.

use serde::{Deserialize, Serialize};

use crate::audio_fx::AudioFx;
use crate::envelope::{Envelope, EnvelopeKind};
use crate::event::Event;
use crate::ids::{EventId, TrackId};
use crate::time::Time;
use crate::transition::BlendMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrackKind {
    Video,
    Audio,
}

impl TrackKind {
    /// Highest level an event of this kind can reach: full opacity for
    /// video, +6 dB for audio.
    pub fn max_level(self) -> f32 {
        match self {
            TrackKind::Video => 1.0,
            TrackKind::Audio => 2.0,
        }
    }

    /// Default header colour (soft blue for video, soft green for audio).
    pub fn default_color(self) -> [u8; 3] {
        match self {
            TrackKind::Video => [0x5B, 0x8F, 0xC7],
            TrackKind::Audio => [0x5F, 0xA8, 0x7A],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub kind: TrackKind,
    pub name: String,
    pub color: [u8; 3],
    pub mute: bool,
    pub solo: bool,
    /// Track level: composite opacity for video, linear volume for audio.
    pub level: f32,
    /// Stereo pan for audio tracks (-1.0 = left, 1.0 = right).
    pub pan: f32,
    /// How a video track is laid over those below.
    #[serde(default)]
    pub blend: BlendMode,
    /// Events sorted by start time. Use [`Track::insert_event`] and
    /// [`Track::sort_events`] to preserve the ordering.
    pub events: Vec<Event>,
    pub envelopes: Vec<Envelope>,
    /// Effects of an audio track.
    #[serde(default)]
    pub audio_fx: AudioFx,
    /// Height of the track lane in the timeline, in points.
    #[serde(default = "default_height")]
    pub height: f32,
}

pub const DEFAULT_TRACK_HEIGHT: f32 = 76.0;
pub const MIN_TRACK_HEIGHT: f32 = 30.0;
pub const MAX_TRACK_HEIGHT: f32 = 400.0;

fn default_height() -> f32 {
    DEFAULT_TRACK_HEIGHT
}

impl Track {
    pub fn new(id: TrackId, kind: TrackKind, name: impl Into<String>) -> Self {
        Self {
            id,
            kind,
            name: name.into(),
            color: kind.default_color(),
            mute: false,
            solo: false,
            level: 1.0,
            pan: 0.0,
            blend: BlendMode::Normal,
            events: Vec::new(),
            envelopes: Vec::new(),
            audio_fx: AudioFx::default(),
            height: DEFAULT_TRACK_HEIGHT,
        }
    }

    /// Set the lane height, within the allowed range.
    pub fn set_height(&mut self, height: f32) {
        self.height = height.clamp(MIN_TRACK_HEIGHT, MAX_TRACK_HEIGHT);
    }

    pub fn event(&self, id: EventId) -> Option<&Event> {
        self.events.iter().find(|e| e.id == id)
    }

    pub fn event_mut(&mut self, id: EventId) -> Option<&mut Event> {
        self.events.iter_mut().find(|e| e.id == id)
    }

    /// Events under `time`, in start order.
    pub fn events_at(&self, time: Time) -> impl Iterator<Item = &Event> {
        self.events.iter().filter(move |e| e.contains(time))
    }

    /// Whether nothing is on the track between two instants.
    pub fn is_free(&self, start: Time, end: Time) -> bool {
        self.events.iter().all(|event| event.end() <= start || end <= event.start)
    }

    /// Insert an event at its sorted position.
    pub fn insert_event(&mut self, event: Event) {
        let key = (event.start, event.id);
        let index = self.events.partition_point(|e| (e.start, e.id) < key);
        self.events.insert(index, event);
    }

    pub fn remove_event(&mut self, id: EventId) -> Option<Event> {
        let index = self.events.iter().position(|e| e.id == id)?;
        Some(self.events.remove(index))
    }

    /// Restore the start ordering after event positions were changed.
    pub fn sort_events(&mut self) {
        self.events.sort_by_key(|e| (e.start, e.id));
    }

    /// End of the last event, or zero for an empty track.
    pub fn end(&self) -> Time {
        self.events.iter().map(Event::end).max().unwrap_or(Time::ZERO)
    }

    pub fn envelope(&self, kind: EnvelopeKind) -> Option<&Envelope> {
        self.envelopes.iter().find(|e| e.kind == kind)
    }

    /// Kinds of envelopes that make sense on this track.
    pub fn envelope_kinds(&self) -> &'static [EnvelopeKind] {
        match self.kind {
            TrackKind::Video => &[EnvelopeKind::Opacity],
            TrackKind::Audio => &[EnvelopeKind::Volume, EnvelopeKind::Pan],
        }
    }

    fn envelope_value(&self, kind: EnvelopeKind, time: Time) -> f32 {
        self.envelope(kind).and_then(|envelope| envelope.value_at(time)).unwrap_or(kind.neutral())
    }

    /// Level of the track at `time`: its fader and its envelope.
    pub fn level_at(&self, time: Time) -> f32 {
        let kind = match self.kind {
            TrackKind::Video => EnvelopeKind::Opacity,
            TrackKind::Audio => EnvelopeKind::Volume,
        };
        self.level * self.envelope_value(kind, time)
    }

    /// Stereo pan of the track at `time`: its slider moved by its envelope.
    pub fn pan_at(&self, time: Time) -> f32 {
        (self.pan + self.envelope_value(EnvelopeKind::Pan, time)).clamp(-1.0, 1.0)
    }

    /// The envelope of the given kind, created empty if missing.
    pub fn envelope_mut(&mut self, kind: EnvelopeKind) -> &mut Envelope {
        let index = match self.envelopes.iter().position(|e| e.kind == kind) {
            Some(index) => index,
            None => {
                self.envelopes.push(Envelope::new(kind));
                self.envelopes.len() - 1
            }
        };
        &mut self.envelopes[index]
    }
}
