//! The audio mix: turns a project and its decoded sources into output samples.
//!
//! [`Mixer`] only depends on its arguments, so that everything it has to get
//! right (levels, fades, crossfades, mute/solo, time-stretch, reverse) is
//! unit tested without an audio device. It runs on the mixer thread, never
//! in the audio callback.

use std::collections::{HashMap, HashSet};
use std::thread;

use crossbeam_channel::{Receiver, Sender};

use vegars_core::{event_gain_at, AudioSource, Event, Project, Time, Track, TrackId, TrackKind};

use crate::dsp::limiter::Limiter;
use crate::dsp::track_fx::TrackFx;
use crate::pcm::{PcmSnapshot, PcmWindow, PCM_RATE};
use crate::stretch::StretchMap;

/// Decoded audio of the media used by a project, stream by stream.
pub type Sources = HashMap<AudioSource, PcmSnapshot>;

/// Whether an event plays its source at the speed it was recorded at. One that
/// was stretched and brought back can miss it by a rounding.
fn at_normal_speed(event: &Event) -> bool {
    (event.rate - 1.0).abs() < 1e-6
}

/// The speed at which the sound of an event is stretched. Pieces sped up
/// together get speeds that differ by a rounding: brought to the same one, they
/// share what is computed. Over an hour, it moves the sound by a few samples at most.
fn stretch_rate(event: &Event) -> f64 {
    (event.rate * 1e8).round() / 1e8
}

/// What identifies a part of a stretched sound. The place of an event is not
/// in it: those that play the same part, such as the two sides of a cut, share
/// it and go on from one another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct StretchKey {
    source: AudioSource,
    rate_bits: u64,
    part: usize,
}

impl StretchKey {
    /// The parts of its stretched sound that `event` plays between two instants,
    /// or none if it plays its source as it is: at normal speed, without pitch
    /// preservation, or without media.
    fn of(event: &Event, (from, to): (Time, Time)) -> impl Iterator<Item = Self> {
        let source = event.audio_source().filter(|_| event.preserve_pitch && !at_normal_speed(event));
        let part_at = |time: Time| {
            let elapsed = if event.reversed { event.end() - time } else { time - event.start };
            let seconds = event.source_offset.as_secs_f64() / stretch_rate(event) + elapsed.as_secs_f64();
            StretchMap::part_of((seconds * f64::from(PCM_RATE)) as i64)
        };
        let (a, b) = (part_at(from.max(event.start)), part_at(to.min(event.end())));
        let rate_bits = stretch_rate(event).to_bits();
        source
            .into_iter()
            .flat_map(move |source| (a.min(b)..=a.max(b)).map(move |part| Self { source, rate_bits, part }))
    }

    fn rate(&self) -> f64 {
        f64::from_bits(self.rate_bits)
    }
}

struct Stretched {
    map: StretchMap,
    /// The source as it was when this was computed.
    source: PcmSnapshot,
}

type StretchResult = (StretchKey, StretchMap, PcmSnapshot);

/// Parts prepared at the same time: half of the processor is left to playback
/// and to the pictures.
fn stretch_workers() -> usize {
    thread::available_parallelism().map_or(2, |count| (count.get() / 2).max(2))
}

/// Pitch-preserved versions of the stretched events' audio.
///
/// Stretching is computed on worker threads, one part of a sound at a time;
/// until a part is ready the mixer plays that event resampled, so playback
/// never waits.
pub struct StretchCache {
    ready: HashMap<StretchKey, Stretched>,
    /// Being computed. What comes next is only chosen when one of them is done:
    /// nothing is computed for events that have changed since.
    pending: HashSet<StretchKey>,
    /// Whether some parts are still to be started.
    waiting: bool,
    sender: Sender<StretchResult>,
    receiver: Receiver<StretchResult>,
}

impl Default for StretchCache {
    fn default() -> Self {
        let (sender, receiver) = crossbeam_channel::unbounded();
        Self { ready: HashMap::new(), pending: HashSet::new(), waiting: false, sender, receiver }
    }
}

impl StretchCache {
    /// Whether some stretched audio is still to be computed. It only goes on
    /// when [`prepare`](Self::prepare) is called again.
    pub fn is_busy(&self) -> bool {
        self.waiting || !self.pending.is_empty()
    }

    /// Bring the cache in line with `project`: take what the workers finished,
    /// forget what no event uses any more and start computing what is missing
    /// between the two instants of `range`.
    pub fn prepare(&mut self, project: &Project, sources: &Sources, range: (Time, Time)) {
        while let Ok((key, map, source)) = self.receiver.try_recv() {
            self.pending.remove(&key);
            self.ready.insert(key, Stretched { map, source });
        }
        let tracks = project.tracks.iter().filter(|track| track.kind == TrackKind::Audio);
        let events = tracks.flat_map(|track| &track.events).filter(|event| !event.muted);
        let heard = events.filter(|event| event.start < range.1 && range.0 < event.end());
        let mut wanted = HashSet::new();
        // In the order of the events: what plays first is ready first.
        let ordered: Vec<StretchKey> =
            heard.flat_map(|event| StretchKey::of(event, range)).filter(|key| wanted.insert(*key)).collect();
        // A media can be given another file: what was made from the previous one is wrong.
        self.ready.retain(|key, stretched| {
            wanted.contains(key) && sources.get(&key.source).is_none_or(|source| source.continues(&stretched.source))
        });
        self.waiting = false;
        for key in ordered {
            let Some(source) = sources.get(&key.source) else { continue };
            let looks_at = StretchMap::looks_at(key.part, key.rate());
            // A part computed while its source was still being decoded is redone,
            // and one that the decoding has not reached has nothing to play yet.
            let known = self.ready.get(&key).map_or(looks_at.start, |stretched| stretched.source.frames());
            if known >= looks_at.end || source.frames() <= known || self.pending.contains(&key) {
                continue;
            }
            if self.pending.len() >= stretch_workers() {
                self.waiting = true;
                break;
            }
            self.pending.insert(key);
            let (source, sender) = (source.clone(), self.sender.clone());
            thread::spawn(move || {
                let map = StretchMap::new(&source, key.part, key.rate());
                // The cache may be gone by the time this is done.
                let _ = sender.send((key, map, source));
            });
        }
    }

    /// How to stretch the sound of `event` between two instants less than a
    /// second apart.
    fn get(&self, event: &Event, between: (Time, Time)) -> Option<&StretchMap> {
        let key = StretchKey::of(event, between).next()?;
        self.ready.get(&key).map(|stretched| &stretched.map)
    }
}

/// The sound of an event over a few milliseconds, ready to be read.
enum Reader<'a> {
    /// The source as it is, faster or slower.
    Resampled(PcmWindow),
    /// The stretched sound, which plays at normal speed.
    PitchKept(&'a StretchMap, PcmWindow),
}

impl<'a> Reader<'a> {
    /// What is needed to play `source`, or its stretched sound, between two of
    /// its positions, in seconds.
    fn new(source: &PcmSnapshot, stretched: Option<&'a StretchMap>, between: [f64; 2]) -> Self {
        let [from, to] = between.map(|seconds| seconds * f64::from(PCM_RATE));
        // Interpolation takes one more frame; one on each side absorbs rounding.
        let (first, last) = (from.min(to).floor() as i64 - 1, from.max(to).ceil() as i64 + 2);
        match stretched {
            None => Self::Resampled(source.window(first, last)),
            Some(map) => Self::PitchKept(map, map.window(source, first, last)),
        }
    }

    /// The sound at one of these positions.
    fn sample(&self, seconds: f64) -> [f32; 2] {
        let position = seconds * f64::from(PCM_RATE);
        match self {
            Self::Resampled(window) => window.sample(position),
            Self::PitchKept(map, window) => map.sample(window, position),
        }
    }
}

/// Level of `event` at `time`: envelope or gain, fades and crossfades.
/// Zero outside the event.
fn event_level(track: &Track, event: &Event, time: Time) -> f32 {
    if !event.contains(time) {
        return 0.0;
    }
    event_gain_at(track, event.id, time).unwrap_or(0.0) * event.level_at(time)
}

/// Left and right gains of a track at `time`: its level, balanced by its pan.
fn track_gains(track: &Track, time: Time) -> [f32; 2] {
    let (level, pan) = (track.level_at(time), track.pan_at(time));
    [level * (1.0 - pan).min(1.0), level * (1.0 + pan).min(1.0)]
}

/// Longest run of frames over which levels are interpolated. Longer blocks
/// are cut in runs of this length, so that the mix does not depend on how
/// much is asked for at once: an export sounds like playback.
const RUN_FRAMES: usize = 256;

/// Length of the ramp, in seconds, that avoids a click where an event starts
/// after silence or ends before it.
const DECLICK: f64 = 0.001;

/// The instants where the level of an event of `track` can jump, from `low`
/// to `high` included: levels are only interpolated between two of them.
fn level_breaks(track: &Track, low: Time, high: Time) -> Vec<Time> {
    let mut breaks = vec![low, high];
    let edges = track.events.iter().flat_map(|event| [event.start, event.end()]);
    breaks.extend(edges.filter(|edge| low < *edge && *edge < high));
    breaks.sort_unstable();
    breaks.dedup();
    breaks
}

/// Whether the sound of the track stops short at the start and at the end of
/// `event`: nothing else plays there. Where another event takes over, a cut
/// must stay a cut.
fn open_edges(track: &Track, event: &Event) -> [bool; 2] {
    let (start, end) = (event.start, event.end());
    let others = || track.events.iter().filter(|other| other.id != event.id && !other.muted);
    [
        !others().any(|other| other.start < start && start <= other.end()),
        !others().any(|other| other.start <= end && end < other.end()),
    ]
}

/// Mixes a project as it goes.
///
/// The sound of each track goes through its own bus, then all of them through
/// the master bus. Their processors remember what they have just heard; when
/// playback jumps somewhere else, they start afresh.
pub struct Mixer {
    sample_rate: f64,
    /// Where and at which step the sound mixed last goes on.
    next: Option<(f64, f64)>,
    /// `None` when the master bus has no limiter.
    limiter: Option<Limiter>,
    /// Gain of the mix before the limiter.
    gain: f32,
    /// Effects at work, for the tracks that have some.
    fx: HashMap<TrackId, TrackFx>,
    /// The sound of each audible track.
    buses: Vec<Vec<f32>>,
}

impl Mixer {
    /// A mixer for a device or a file playing `sample_rate` frames per second.
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: f64::from(sample_rate),
            next: None,
            limiter: None,
            gain: 1.0,
            fx: HashMap::new(),
            buses: Vec::new(),
        }
    }

    /// Turn the whole mix up or down before the limiter.
    pub fn with_gain(mut self, gain: f32) -> Self {
        self.gain = gain;
        self
    }

    /// Mix interleaved stereo frames into `out`.
    ///
    /// The first frame is the mix at timeline position `start` (in seconds)
    /// and each following frame is `step` seconds further: `step` is the
    /// playback speed divided by the output sample rate, negative when playing
    /// in reverse. Time-stretched events play at their original pitch when
    /// `stretched` holds how.
    ///
    /// Levels are evaluated every [`RUN_FRAMES`] frames, and wherever an event
    /// starts or ends, and interpolated in between: cuts are exact to the sample.
    pub fn mix(
        &mut self,
        project: &Project,
        sources: &Sources,
        stretched: Option<&StretchCache>,
        start: f64,
        step: f64,
        out: &mut [f32],
    ) {
        let frames = out.len() / 2;
        let limiting = project.master.limiter.enabled;
        let continues = self.next.is_some_and(|(next, same)| same == step && (next - start).abs() < step.abs() / 2.0);
        if !continues || limiting != self.limiter.is_some() {
            self.limiter = limiting.then(|| Limiter::new(self.sample_rate));
            self.fx.clear();
            // The limiter gives back what it received a few milliseconds
            // earlier: feed it that much in advance, for the sound to be heard
            // at its place.
            let mut ahead = vec![0.0; self.latency() * 2];
            self.process(project, sources, stretched, start, step, &mut ahead);
        }
        let ahead = self.latency() as f64 * step;
        self.process(project, sources, stretched, start + ahead, step, out);
        self.next = Some((start + step * frames as f64, step));
    }

    /// Frames mixed ahead of those returned.
    fn latency(&self) -> usize {
        self.limiter.as_ref().map_or(0, Limiter::latency)
    }

    /// Mix from `start` and send the result through the master bus.
    fn process(
        &mut self,
        project: &Project,
        sources: &Sources,
        stretched: Option<&StretchCache>,
        start: f64,
        step: f64,
        out: &mut [f32],
    ) {
        for (index, run) in out.chunks_mut(RUN_FRAMES * 2).enumerate() {
            run.fill(0.0);
            let run_start = start + step * (index * RUN_FRAMES) as f64;
            self.mix_run(project, sources, stretched, run_start, step, run);
        }
        let ceiling = project.master.limiter.ceiling();
        for frame in out.as_chunks_mut::<2>().0 {
            *frame = frame.map(|sample| sample * self.gain);
            if let Some(limiter) = &mut self.limiter {
                *frame = limiter.push(*frame, ceiling);
            }
            // Without a limiter, the sum of several tracks can exceed full
            // scale: clip rather than wrap.
            *frame = frame.map(|sample| sample.clamp(-1.0, 1.0));
        }
    }

    /// Add up the audible tracks over at most [`RUN_FRAMES`] frames.
    fn mix_run(
        &mut self,
        project: &Project,
        sources: &Sources,
        stretched: Option<&StretchCache>,
        start: f64,
        step: f64,
        out: &mut [f32],
    ) {
        let frames = out.len() / 2;
        let end = start + step * frames as f64;
        let any_solo = project.tracks.iter().any(|track| track.kind == TrackKind::Audio && track.solo);
        let audible = project
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Audio && !track.mute && (!any_solo || track.solo));
        let audible: Vec<&Track> = audible.map(|track| track.as_ref()).collect();
        self.fx.retain(|id, _| audible.iter().any(|track| track.id == *id && track.audio_fx.is_active()));

        self.buses.resize_with(audible.len(), Vec::new);
        let mut heard = Vec::with_capacity(audible.len());
        for (track, bus) in audible.iter().zip(&mut self.buses) {
            bus.clear();
            bus.resize(out.len(), 0.0);
            heard.push(mix_events(track, sources, stretched, start, step, bus));
        }
        // What ducks a track is listened to before any effect, so that the
        // order of the tracks does not matter.
        let time = Time::from_secs_f64(start);
        let keys: Vec<Vec<f32>> = audible
            .iter()
            .map(|track| {
                let ducking = track.audio_fx.ducking;
                let source = ducking.source.filter(|_| ducking.enabled);
                let Some(index) = audible.iter().position(|other| Some(other.id) == source) else { return Vec::new() };
                let level = audible[index].level_at(time);
                let frames = self.buses[index].as_chunks::<2>().0.iter();
                frames.map(|[left, right]| left.abs().max(right.abs()) * level).collect()
            })
            .collect();

        for (((track, bus), heard), key) in audible.iter().zip(&mut self.buses).zip(heard).zip(&keys) {
            if track.audio_fx.is_active() {
                // Also in silence: effects have to settle down.
                self.fx.entry(track.id).or_default().process(&track.audio_fx, self.sample_rate, key, bus);
            } else if !heard {
                continue;
            }
            let from = track_gains(track, time);
            let to = track_gains(track, Time::from_secs_f64(end));
            for (index, (mixed, sample)) in out.iter_mut().zip(bus.iter()).enumerate() {
                let (progress, channel) = ((index / 2) as f32 / frames as f32, index % 2);
                *mixed += sample * (from[channel] + (to[channel] - from[channel]) * progress);
            }
        }
    }
}

/// Add the events of `track` to `out`, over at most [`RUN_FRAMES`] frames,
/// before the level of the track. Returns whether there was any.
fn mix_events(
    track: &Track,
    sources: &Sources,
    stretched: Option<&StretchCache>,
    start: f64,
    step: f64,
    out: &mut [f32],
) -> bool {
    let frames = out.len() / 2;
    let end = start + step * frames as f64;
    let (low, high) = (Time::from_secs_f64(start.min(end)), Time::from_secs_f64(start.max(end)));
    // Index of the first frame at or past `time`, in playing order. Hours into a
    // timeline, a position is only known to a small part of a frame.
    let frame_at = |time: Time| (((time.as_secs_f64() - start) / step - 1e-3).ceil().max(0.0) as usize).min(frames);
    let breaks = level_breaks(track, low, high);
    let mut heard = false;
    let playing = |event: &&Event| !event.muted && event.start < high && low < event.end();
    for event in track.events.iter().filter(playing) {
        let Some(source) = event.audio_source().and_then(|source| sources.get(&source)) else { continue };
        let (event_start, event_end) = (event.start.as_secs_f64(), event.end().as_secs_f64());
        let pitch_kept = stretched.and_then(|cache| cache.get(event, (low, high)));
        // Where the event starts in what is read, and at which pace it goes on:
        // one second of a stretched sound stands for `rate` seconds of source.
        let source_offset = event.source_offset.as_secs_f64();
        let (offset, pace) = match pitch_kept {
            Some(_) => (source_offset / stretch_rate(event), 1.0),
            None => (source_offset, if at_normal_speed(event) { 1.0 } else { event.rate }),
        };
        let [open_start, open_end] = open_edges(track, event);
        heard = true;

        for span in breaks.windows(2) {
            let (from, to) = (span[0], span[1]);
            // An event covers a span entirely or not at all.
            let (level_from, level_to) =
                (event_level(track, event, from), event_level(track, event, to - Time::from_ticks(1)));
            if level_from == 0.0 && level_to == 0.0 {
                continue;
            }
            let (from_seconds, length) = (from.as_secs_f64(), (to - from).as_secs_f64());
            let covered = if step > 0.0 { frame_at(from)..frame_at(to) } else { frame_at(to)..frame_at(from) };
            if covered.is_empty() {
                continue;
            }
            let time_of = |index: usize| start + step * index as f64;
            let read_at = |time: f64| {
                if pace == 1.0 {
                    // Whole samples apart: reading between two of them would
                    // dull the sound, for ten millionths of a second.
                    let whole = |seconds: f64| (seconds * f64::from(PCM_RATE)).round() / f64::from(PCM_RATE);
                    return if event.reversed {
                        whole(offset + event_end) - time
                    } else {
                        whole(offset - event_start) + time
                    };
                }
                let elapsed = if event.reversed { event_end - time } else { time - event_start };
                offset + elapsed * pace
            };
            let between = [covered.start, covered.end].map(|index| read_at(time_of(index)));
            let reader = Reader::new(source, pitch_kept, between);
            for index in covered {
                let time = time_of(index);
                let progress = ((time - from_seconds) / length).clamp(0.0, 1.0) as f32;
                let mut level = level_from + (level_to - level_from) * progress;
                if open_start {
                    level *= ((time - event_start) / DECLICK).clamp(0.0, 1.0) as f32;
                }
                if open_end {
                    level *= ((event_end - time) / DECLICK).clamp(0.0, 1.0) as f32;
                }
                let [left, right] = event.channels.of(reader.sample(read_at(time)));
                out[index * 2] += left * level;
                out[index * 2 + 1] += right * level;
            }
        }
    }
    heard
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use vegars_core::{ops, Channels, EventId, EventSpec};

    use super::*;
    use crate::pcm::PcmStore;

    const RATE: f64 = PCM_RATE as f64;

    /// Mix one block by itself.
    fn mix_block(project: &Project, sources: &Sources, start: f64, step: f64, out: &mut [f32]) {
        mix_block_with(project, sources, None, start, step, out);
    }

    fn mix_block_with(
        project: &Project,
        sources: &Sources,
        stretched: Option<&StretchCache>,
        start: f64,
        step: f64,
        out: &mut [f32],
    ) {
        Mixer::new(PCM_RATE).mix(project, sources, stretched, start, step, out);
    }

    /// Every stretched sound of `project`.
    fn stretch(cache: &mut StretchCache, project: &Project, sources: &Sources) {
        loop {
            cache.prepare(project, sources, (Time::ZERO, project.duration()));
            if !cache.is_busy() {
                return;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// A source where the left channel holds `left` and the right `right`, for `seconds`.
    fn constant(left: i16, right: i16, seconds: f64) -> PcmSnapshot {
        let frames = (RATE * seconds) as usize;
        PcmStore::from_samples(&[left, right].repeat(frames)).snapshot()
    }

    /// A source whose value rises linearly from 0 to half scale over `seconds`.
    fn ramp(seconds: f64) -> PcmSnapshot {
        let frames = (RATE * seconds) as usize;
        let samples: Vec<i16> = (0..frames).flat_map(|n| [(n as f64 / frames as f64 * 16_384.0) as i16; 2]).collect();
        PcmStore::from_samples(&samples).snapshot()
    }

    struct Fixture {
        project: Project,
        sources: Sources,
        track: TrackId,
    }

    impl Fixture {
        fn new() -> Self {
            let mut project = Project::new("mix");
            // Levels are checked as they are, up to full scale.
            project.master.limiter.enabled = false;
            let track = project.add_track(TrackKind::Audio, "Audio 1");
            Self { project, sources: Sources::new(), track }
        }

        /// Add an event playing `source` on `track`.
        fn add_on(&mut self, track: TrackId, source: PcmSnapshot, start: f64, length: f64) -> EventId {
            let media = self.project.add_media(format!("{}.wav", self.sources.len()), Time::from_secs(60), None, None);
            self.sources.insert(AudioSource::main(media), source);
            let spec = EventSpec {
                name: "clip".into(),
                media: Some(media),
                start: Time::from_secs_f64(start),
                length: Time::from_secs_f64(length),
                source_offset: Time::ZERO,
            };
            self.project.add_event(track, spec).unwrap()
        }

        fn add(&mut self, source: PcmSnapshot, start: f64, length: f64) -> EventId {
            self.add_on(self.track, source, start, length)
        }

        /// Mix `frames` frames at normal speed from `start`; returns the left channel.
        fn left(&self, start: f64, frames: usize) -> Vec<f32> {
            self.mix(start, 1.0, frames).as_chunks::<2>().0.iter().map(|frame| frame[0]).collect()
        }

        fn mix(&self, start: f64, speed: f64, frames: usize) -> Vec<f32> {
            let mut out = vec![0.0; frames * 2];
            mix_block(&self.project, &self.sources, start, speed / RATE, &mut out);
            out
        }
    }

    fn near(actual: f32, expected: f32) -> bool {
        (actual - expected).abs() < 2e-3
    }

    #[test]
    fn an_event_plays_its_source_and_silence_surrounds_it() {
        let mut fixture = Fixture::new();
        fixture.add(constant(16_384, -8192, 10.0), 1.0, 2.0);

        let inside = fixture.mix(1.5, 1.0, 64);
        assert!(inside.as_chunks::<2>().0.iter().all(|frame| near(frame[0], 0.5) && near(frame[1], -0.25)));
        assert!(fixture.left(0.2, 64).iter().all(|sample| *sample == 0.0));
        assert!(fixture.left(4.0, 64).iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn one_channel_is_heard_on_both_sides() {
        let mut fixture = Fixture::new();
        let event = fixture.add(constant(16_384, -8192, 10.0), 0.0, 5.0);
        let mut heard = |channels, stretched: bool| {
            let playing = fixture.project.event_mut(event).unwrap();
            (playing.channels, playing.rate) = (channels, if stretched { 0.5 } else { 1.0 });
            let mut cache = StretchCache::default();
            stretch(&mut cache, &fixture.project, &fixture.sources);
            let mut out = [0.0; 2];
            mix_block_with(&fixture.project, &fixture.sources, Some(&cache), 1.0, 1.0 / RATE, &mut out);
            out.map(|sample| (sample * 100.0).round() / 100.0)
        };
        for stretched in [false, true] {
            assert_eq!(heard(Channels::Both, stretched), [0.5, -0.25]);
            assert_eq!(heard(Channels::Left, stretched), [0.5; 2]);
            assert_eq!(heard(Channels::Right, stretched), [-0.25; 2]);
        }
    }

    #[test]
    fn a_muted_event_is_as_if_it_were_not_there() {
        let mut fixture = Fixture::new();
        let ids = [(0.0, 16_384), (1.0, 8192)].map(|(at, level)| fixture.add(constant(level, level, 10.0), at, 1.0));
        fixture.project.event_mut(ids[0]).unwrap().muted = true;
        assert!(fixture.left(0.5, 64).iter().all(|sample| *sample == 0.0));
        assert!(near(fixture.left(1.5, 8)[0], 0.25));
        // Nothing is heard before the second one: it starts without a click.
        let start = fixture.left(1.0, 96);
        assert!(start[0] < 0.01 && start[24] < 0.2 && near(start[95], 0.25), "{:?}", &start[..4]);
        // Over another one, it neither replaces it nor fades it.
        let music = fixture.add(constant(16_384, 16_384, 10.0), 10.0, 6.0);
        for (at, length) in [(12.0, 1.0), (15.0, 3.0)] {
            let jingle = fixture.add(constant(3000, 3000, 10.0), at, length);
            assert!(!near(fixture.left(at + 0.5, 8)[0], 0.5));
            fixture.project.event_mut(jingle).unwrap().muted = true;
            for time in [at - 0.002, at + 0.001, at + 0.5, at + 0.9] {
                assert!(fixture.left(time, 96).iter().all(|sample| near(*sample, 0.5)), "at {time}");
            }
        }
        fixture.project.track_mut(fixture.track).unwrap().remove_event(music);
        // Alone, there is only silence.
        fixture.project.event_mut(ids[1]).unwrap().muted = true;
        assert!(fixture.left(0.0, 2048).iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn events_play_the_stream_they_point_to() {
        let mut fixture = Fixture::new();
        let event = fixture.add(constant(16_384, 16_384, 10.0), 0.0, 5.0);
        let media = fixture.project.event(event).unwrap().media.unwrap();
        fixture.sources.insert(AudioSource { media, stream: Some(2) }, constant(8192, 8192, 10.0));
        fixture.sources.insert(AudioSource { media, stream: Some(3) }, tone());
        assert!(near(fixture.left(1.0, 8)[0], 0.5));

        fixture.project.event_mut(event).unwrap().audio_stream = Some(2);
        assert!(near(fixture.left(1.0, 8)[0], 0.25));
        // A stream the file does not have is silent, not replaced by another.
        fixture.project.event_mut(event).unwrap().audio_stream = Some(7);
        assert!(near(fixture.left(1.0, 8)[0], 0.0));

        // Two streams of one file, stretched alike, keep their own sound.
        fixture.project.event_mut(event).unwrap().audio_stream = Some(2);
        let second = fixture.project.add_track(TrackKind::Audio, "Audio 2");
        let other = fixture.add_on(second, constant(0, 0, 1.0), 0.0, 5.0);
        for (id, stream) in [(event, 2), (other, 3)] {
            let event = fixture.project.event_mut(id).unwrap();
            (event.media, event.audio_stream, event.rate) = (Some(media), Some(stream), 0.5);
        }
        let mut cache = StretchCache::default();
        stretch(&mut cache, &fixture.project, &fixture.sources);
        assert_eq!(cache.ready.len(), 2);
        let mut out = vec![0.0; PCM_RATE as usize];
        fixture.project.track_mut(second).unwrap().mute = true;
        mix_block_with(&fixture.project, &fixture.sources, Some(&cache), 1.0, 1.0 / RATE, &mut out);
        assert!(out.iter().all(|sample| (sample - 0.25).abs() < 0.01), "constant sound expected");
        fixture.project.track_mut(second).unwrap().solo = true;
        fixture.project.track_mut(second).unwrap().mute = false;
        mix_block_with(&fixture.project, &fixture.sources, Some(&cache), 1.0, 1.0 / RATE, &mut out);
        assert!((pitch(&out) - 440.0).abs() < 12.0, "{} Hz", pitch(&out));
    }

    #[test]
    fn track_level_mute_solo_and_pan_apply() {
        let mut fixture = Fixture::new();
        let second = fixture.project.add_track(TrackKind::Audio, "Audio 2");
        fixture.add(constant(16_384, 16_384, 10.0), 0.0, 5.0);
        fixture.add_on(second, constant(8192, 8192, 10.0), 0.0, 5.0);
        let first = fixture.track;

        // Both tracks add up.
        assert!(near(fixture.left(1.0, 8)[0], 0.75));

        fixture.project.track_mut(first).unwrap().level = 0.5;
        assert!(near(fixture.left(1.0, 8)[0], 0.5));

        fixture.project.track_mut(first).unwrap().mute = true;
        assert!(near(fixture.left(1.0, 8)[0], 0.25));

        fixture.project.track_mut(first).unwrap().mute = false;
        fixture.project.track_mut(first).unwrap().solo = true;
        assert!(near(fixture.left(1.0, 8)[0], 0.25));

        // Panned hard right, the soloed track leaves the left channel.
        fixture.project.track_mut(first).unwrap().pan = 1.0;
        let frame = fixture.mix(1.0, 1.0, 8);
        assert!(near(frame[0], 0.0) && near(frame[1], 0.25));
    }

    #[test]
    fn track_envelopes_move_the_volume_and_the_pan() {
        use vegars_core::{EnvelopeKind, EnvelopePoint};
        let mut fixture = Fixture::new();
        let track = fixture.track;
        fixture.add(constant(16_384, 16_384, 20.0), 0.0, 10.0);
        fixture.project.track_mut(track).unwrap().level = 0.5;
        for (kind, points) in [
            (EnvelopeKind::Volume, [(2, 1.0), (4, 0.0), (6, 2.0)].as_slice()),
            (EnvelopeKind::Pan, &[(6, 0.0), (8, -1.0)]),
        ] {
            ops::add_track_envelope(&mut fixture.project, track, kind).unwrap();
            for (time, value) in points {
                let point = EnvelopePoint { time: Time::from_secs(*time), value: *value, curve: Default::default() };
                ops::set_track_envelope_point(&mut fixture.project, track, kind, None, point).unwrap();
            }
        }
        for (time, left, right) in [(1.0, 0.25, 0.25), (3.0, 0.125, 0.125), (4.0, 0.0, 0.0), (6.0, 0.5, 0.5)] {
            let frame = fixture.mix(time, 1.0, 4);
            assert!(near(frame[0], left) && near(frame[1], right), "at {time}: {frame:?}");
        }
        let frame = fixture.mix(7.0, 1.0, 4);
        assert!(near(frame[0], 0.5) && near(frame[1], 0.25), "{frame:?}");
        // No step from a block to the next, whatever their size.
        let mut mixer = Mixer::new(PCM_RATE);
        let mut last = None;
        for block in 0..100 {
            let mut out = vec![0.0; 1600];
            let start = 2.5 + f64::from(block) * 800.0 / RATE;
            mixer.mix(&fixture.project, &fixture.sources, None, start, 1.0 / RATE, &mut out);
            for sample in out.iter().step_by(2) {
                assert!(last.is_none_or(|last: f32| (last - sample).abs() < 1e-4));
                last = Some(*sample);
            }
        }
    }

    #[test]
    fn music_makes_room_for_the_voice_whatever_the_order_of_the_tracks() {
        for voice_first in [true, false] {
            let mut fixture = Fixture::new();
            let second = fixture.project.add_track(TrackKind::Audio, "Audio 2");
            let (voice, music) = if voice_first { (fixture.track, second) } else { (second, fixture.track) };
            // On different channels, to tell them apart.
            fixture.add_on(voice, constant(0, 8192, 10.0), 4.0, 2.0);
            fixture.add_on(music, constant(16_384, 0, 20.0), 0.0, 10.0);
            let mut fx = vegars_core::AudioFx::default();
            fx.ducking = vegars_core::Ducking { enabled: true, source: Some(voice), amount_db: 12.0, ..fx.ducking };
            ops::set_track_audio_fx(&mut fixture.project, music, fx).unwrap();

            let music_at = |fixture: &Fixture, seconds: f64| {
                let out = fixture.mix(0.0, 1.0, (seconds * RATE) as usize);
                out[out.len() - 2]
            };
            assert!(near(music_at(&fixture, 3.9), 0.5), "nobody speaks");
            assert!(near(music_at(&fixture, 5.5), 0.5 * 0.2512), "{}", music_at(&fixture, 5.5));
            assert!(near(music_at(&fixture, 9.9), 0.5), "{}", music_at(&fixture, 9.9));
            // A voice that is not heard does not count.
            fixture.project.track_mut(voice).unwrap().mute = true;
            assert!(near(music_at(&fixture, 5.5), 0.5));
            fixture.project.track_mut(voice).unwrap().mute = false;
            fixture.project.track_mut(voice).unwrap().level = 0.001;
            assert!(near(music_at(&fixture, 5.5), 0.5));
        }
    }

    #[test]
    fn effects_start_afresh_when_playback_jumps() {
        let mut fixture = Fixture::new();
        fixture.add(tone(), 0.0, 3.0);
        let mut fx = vegars_core::AudioFx::default();
        fx.compressor = vegars_core::Compressor { enabled: true, threshold_db: -30.0, ..fx.compressor };
        ops::set_track_audio_fx(&mut fixture.project, fixture.track, fx).unwrap();
        let fresh = fixture.mix(2.0, 1.0, 4800);
        let mut mixer = Mixer::new(PCM_RATE);
        let mut out = vec![0.0; 9600];
        for start in [0.0, 0.1, 2.0] {
            mixer.mix(&fixture.project, &fixture.sources, None, start, 1.0 / RATE, &mut out);
        }
        assert_eq!(out, fresh);
    }

    #[test]
    fn the_limiter_does_not_shift_the_sound_nor_depend_on_the_blocks() {
        let mut fixture = Fixture::new();
        // Loud and quiet parts, twice, so that the limiter works.
        for (index, start) in [0.0, 1.0, 2.0, 3.0].into_iter().enumerate() {
            let event = fixture.add(tone(), start, 1.0);
            fixture.project.event_mut(event).unwrap().gain = if index % 2 == 0 { 2.0 } else { 0.4 };
        }
        fixture.project.track_mut(fixture.track).unwrap().level = 2.0;
        let limited = |fixture: &Fixture, block: usize, from: f64, speed: f64| {
            let mut project = fixture.project.clone();
            project.master.limiter = vegars_core::MasterLimiter { enabled: true, ceiling_db: -1.0 };
            let mut mixer = Mixer::new(PCM_RATE);
            let mut all = Vec::new();
            while all.len() < 96_000 * 3 {
                let mut out = vec![0.0; block * 2];
                let start = from + speed * (all.len() / 2) as f64 / RATE;
                mixer.mix(&project, &fixture.sources, None, start, speed / RATE, &mut out);
                all.extend(out);
            }
            all.truncate(96_000 * 3);
            all
        };
        for (from, speed) in [(0.0, 1.0), (4.0, -1.0)] {
            let whole = limited(&fixture, 144_000, from, speed);
            assert!(whole.iter().all(|sample| sample.abs() <= 0.8913));
            // An export at 25 frames per second, and playback.
            for block in [1920, 256] {
                let cut = limited(&fixture, block, from, speed);
                assert!(cut.iter().zip(&whole).all(|(a, b)| (a - b).abs() < 1e-3), "block {block}, speed {speed}");
            }
            // In place: a crossing of the original is a crossing of the result.
            let raw = fixture.mix(from, speed, 144_000);
            let moved = raw.iter().zip(&whole).filter(|(a, b)| a.abs() > 0.05 && a.signum() != b.signum()).count();
            assert_eq!(moved, 0, "speed {speed}");
        }
    }

    #[test]
    fn event_gain_envelope_and_fades_shape_the_level() {
        let mut fixture = Fixture::new();
        let event = fixture.add(constant(16_384, 16_384, 20.0), 0.0, 10.0);
        ops::set_event_gain(&mut fixture.project, &[event], 0.5).unwrap();
        assert!(near(fixture.left(5.0, 8)[0], 0.25));

        ops::set_fade_in(&mut fixture.project, event, Time::from_secs(2)).unwrap();
        assert!(near(fixture.left(1.0, 8)[0], 0.125));

        let point = |at: i64, value: f32| vegars_core::EnvelopePoint {
            time: Time::from_secs(at),
            value,
            curve: Default::default(),
        };
        ops::set_envelope_point(&mut fixture.project, event, None, point(4, 2.0)).unwrap();
        ops::set_envelope_point(&mut fixture.project, event, None, point(8, 0.0)).unwrap();
        assert!(near(fixture.left(4.0, 8)[0], 1.0));
        assert!(near(fixture.left(6.0, 8)[0], 0.5));
    }

    #[test]
    fn a_crossfade_keeps_the_level_constant() {
        let mut fixture = Fixture::new();
        fixture.add(constant(16_384, 16_384, 20.0), 0.0, 10.0);
        fixture.add(constant(16_384, 16_384, 20.0), 8.0, 10.0);
        for time in [8.2, 9.0, 9.7] {
            assert!(near(fixture.left(time, 8)[0], 0.5), "at {time}");
        }
    }

    #[test]
    fn audio_on_disk_sounds_the_same_in_every_direction_and_speed() {
        // Twenty seconds that never repeat, with memory for a second and a half.
        let samples: Vec<i16> =
            (0..960_000_u64).flat_map(|n| [(n * n / 7 % 30_011) as i16, (n * 13 % 28_001) as i16 - 14_000]).collect();
        let path = crate::testutil::temp_path("mixed");
        let file = std::fs::File::options().read(true).write(true).create_new(true).open(&path).unwrap();
        let chunks = Arc::new(crate::chunks::ChunkCache::with_budget(5 * crate::pcm::CHUNK_BYTES));
        let on_disk = PcmStore::on_disk(file, Arc::clone(&chunks));
        let mut writer = crate::pcm::PcmWriter::new(&on_disk);
        writer.push(&samples);
        writer.finish();

        let mut fixture = Fixture::new();
        fixture.add(PcmStore::from_samples(&samples).snapshot(), 0.0, 8.0);
        let stretched = fixture.add(PcmStore::from_samples(&samples).snapshot(), 8.0, 4.0);
        let reversed = fixture.add(PcmStore::from_samples(&samples).snapshot(), 12.0, 8.0);
        fixture.project.event_mut(stretched).unwrap().rate = 1.7;
        fixture.project.event_mut(reversed).unwrap().reversed = true;
        let render = |fixture: &Fixture| {
            let mut cache = StretchCache::default();
            stretch(&mut cache, &fixture.project, &fixture.sources);
            let mut all = Vec::new();
            for (from, speed) in [(0.0, 1.0), (20.0, -1.0), (0.0, 4.0), (20.0, -4.0)] {
                let mut position: f64 = from;
                while (0.0..=20.0).contains(&position) {
                    let mut out = [0.0; 512];
                    let step = speed / RATE;
                    mix_block_with(&fixture.project, &fixture.sources, Some(&cache), position, step, &mut out);
                    all.extend(out);
                    position += step * 256.0;
                }
            }
            all
        };
        let expected = render(&fixture);
        fixture.sources.values_mut().for_each(|source| *source = on_disk.snapshot());
        assert!(render(&fixture) == expected);
        assert!(chunks.bytes() <= 5 * crate::pcm::CHUNK_BYTES);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_cut_is_exact_whatever_the_block_size_and_the_direction() {
        // The same sound split at 1 s and 2.0001 s, off any block boundary.
        let mut fixture = Fixture::new();
        for (start, length) in [(0.0, 1.0), (1.0, 1.0001), (2.0001, 1.0)] {
            fixture.add(constant(16_384, 16_384, 10.0), start, length);
        }
        // Playback, then exports at 60 and 25 frames per second.
        for block in [256, 800, 1920] {
            for speed in [1.0, -1.0] {
                let mut position = if speed > 0.0 { 0.5 } else { 2.5 };
                while (0.5..=2.5).contains(&position) {
                    let out = fixture.mix(position, speed, block);
                    assert!(out.iter().all(|sample| near(*sample, 0.5)), "block {block} at {position}, speed {speed}");
                    position += speed * block as f64 / RATE;
                }
            }
        }
    }

    #[test]
    fn the_level_does_not_dip_where_an_event_covers_another() {
        let mut fixture = Fixture::new();
        fixture.add(constant(16_384, 16_384, 10.0), 0.0, 4.0);
        fixture.add(constant(16_384, 16_384, 10.0), 1.003, 1.0);
        assert!(fixture.left(0.9, 60_000).iter().all(|sample| near(*sample, 0.5)));
    }

    #[test]
    fn sound_next_to_silence_starts_and_stops_with_a_short_ramp() {
        let mut fixture = Fixture::new();
        fixture.add(constant(16_384, 16_384, 10.0), 1.0, 1.0);
        let out = fixture.left(0.99, (RATE * 1.02) as usize);
        assert!(out.windows(2).all(|pair| (pair[1] - pair[0]).abs() < 0.02), "no jump");
        // At full level one millisecond in, and until one millisecond before the end.
        let sounding = out.iter().filter(|sample| near(**sample, 0.5)).count();
        assert!((sounding as f64 / RATE - 0.998).abs() < 1e-3, "{sounding}");
        assert_eq!((out[0], out[out.len() - 1]), (0.0, 0.0));
    }

    #[test]
    fn time_stretch_and_source_offset_select_the_right_samples() {
        let mut fixture = Fixture::new();
        let event = fixture.add(ramp(10.0), 2.0, 4.0);
        // One second into the event at 1x: one tenth of the ramp.
        assert!(near(fixture.left(3.0, 4)[0], 0.05));

        fixture.project.event_mut(event).unwrap().source_offset = Time::from_secs(4);
        assert!(near(fixture.left(3.0, 4)[0], 0.25));

        // At 2x the same instant is twice as far into the source.
        fixture.project.event_mut(event).unwrap().rate = 2.0;
        assert!(near(fixture.left(3.0, 4)[0], 0.3));
    }

    /// One second of 440 Hz at half scale, then silence, as a source.
    fn tone() -> PcmSnapshot {
        let frames = PCM_RATE as usize;
        let samples: Vec<i16> = (0..frames * 4)
            .flat_map(|n| {
                let value = (n as f64 * 440.0 * std::f64::consts::TAU / RATE).sin() * 16_384.0;
                [if n < frames * 3 { value as i16 } else { 0 }; 2]
            })
            .collect();
        PcmStore::from_samples(&samples).snapshot()
    }

    /// Frequency of the left channel of a mix, from its upward zero crossings.
    fn pitch(out: &[f32]) -> f64 {
        let left: Vec<f32> = out.as_chunks::<2>().0.iter().map(|frame| frame[0]).collect();
        let crossings = left.windows(2).filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0).count();
        crossings as f64 / (left.len() as f64 / RATE)
    }

    #[test]
    fn stretched_events_keep_their_pitch_unless_told_otherwise() {
        let mut fixture = Fixture::new();
        let event = fixture.add(tone(), 0.0, 1.0);
        // Twice as fast: two seconds of source in one second.
        fixture.project.event_mut(event).unwrap().rate = 2.0;
        let mut cache = StretchCache::default();
        let mix = |fixture: &Fixture, cache: &StretchCache| {
            let mut out = vec![0.0; PCM_RATE as usize];
            mix_block_with(&fixture.project, &fixture.sources, Some(cache), 0.2, 1.0 / RATE, &mut out);
            out
        };

        // Not computed yet: the event plays resampled, an octave up.
        assert!((pitch(&mix(&fixture, &cache)) - 880.0).abs() < 12.0);
        stretch(&mut cache, &fixture.project, &fixture.sources);
        assert!(!cache.is_busy());
        let kept = mix(&fixture, &cache);
        assert!((pitch(&kept) - 440.0).abs() < 12.0, "{} Hz", pitch(&kept));
        assert!(kept.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs())) > 0.4);

        // The option off: resampled again, and nothing is kept for the event.
        ops::set_preserve_pitch(&mut fixture.project, &[event], false).unwrap();
        stretch(&mut cache, &fixture.project, &fixture.sources);
        assert!((pitch(&mix(&fixture, &cache)) - 880.0).abs() < 12.0);
        assert!(cache.ready.is_empty());
    }

    #[test]
    fn cutting_and_trimming_a_stretched_sound_does_not_change_it() {
        // A buzz whose pitch moves: how the windows line up depends on where
        // the search starts.
        let mut turns = 0.0;
        let buzz = |n: i32| {
            turns = (turns + (140.0 + 20.0 * (f64::from(n) / 16_000.0).sin()) / RATE) % 1.0;
            [(turns * 20_000.0) as i16 - 10_000; 2]
        };
        let source = PcmStore::from_samples(&(0..48_000 * 45).flat_map(buzz).collect::<Vec<_>>()).snapshot();
        let mut fixture = Fixture::new();
        let event = fixture.add(source, 0.0, 6.0);
        // It goes from a part of the stretched sound to the next one.
        let playing = fixture.project.event_mut(event).unwrap();
        (playing.rate, playing.source_offset) = (1.5, Time::from_secs(31));
        let mut cache = StretchCache::default();
        let heard = |project: &Project, cache: &mut StretchCache| {
            stretch(cache, project, &fixture.sources);
            let mut out = vec![0.0; 6 * 96_000];
            mix_block_with(project, &fixture.sources, Some(cache), 0.0, 1.0 / RATE, &mut out);
            out
        };
        let whole = heard(&fixture.project, &mut cache);
        let same = |heard: &[f32], from: f64, to: f64| {
            let range = (from * 96_000.0) as usize..(to * 96_000.0) as usize;
            heard[range.clone()].iter().zip(&whole[range]).all(|(a, b)| (a - b).abs() < 1e-4)
        };

        let mut cut = fixture.project.clone();
        for at in [1.48, 2.2, 3.72] {
            ops::split_at(&mut cut, Time::from_secs_f64(at), &[]).unwrap();
        }
        cache.prepare(&cut, &fixture.sources, (Time::ZERO, Time::MAX));
        assert!(!cache.is_busy(), "computed again for a cut");
        // Also in a render, or once the project is opened again.
        assert!(same(&heard(&cut, &mut StretchCache::default()), 0.0, 6.0));

        // Without a piece in the middle, and with the last one drawn out to the
        // left, over the one before it.
        let middle = cut.tracks[0].events[1].id;
        cut.track_mut(fixture.track).unwrap().remove_event(middle);
        let last = cut.tracks[0].events[2].id;
        ops::trim_event_start(&mut cut, last, Time::from_secs(3)).unwrap();
        let out = heard(&cut, &mut StretchCache::default());
        assert!(same(&out, 0.0, 1.478) && same(&out, 2.202, 6.0));
        assert!(!same(&out, 1.48, 2.2));
    }

    #[test]
    fn pieces_sped_up_together_share_what_is_computed() {
        let mut fixture = Fixture::new();
        let first = fixture.add(constant(8192, 8192, 28.0), 0.0, 28.0);
        for at in [3.04, 7.52, 12.2, 18.36, 23.08] {
            ops::split_at(&mut fixture.project, Time::from_secs_f64(at), &[]).unwrap();
        }
        let pieces: Vec<EventId> = fixture.project.all_events().map(|event| event.id).collect();
        ops::group_events(&mut fixture.project, &pieces).unwrap();
        ops::stretch_group(&mut fixture.project, first, ops::Edge::End, Time::from_secs_f64(2.32)).unwrap();
        // The length of each piece is rounded: they have nearly the same speed.
        let speeds: HashSet<u64> = fixture.project.all_events().map(|event| event.rate.to_bits()).collect();
        assert!(speeds.len() > 1);
        let mut cache = StretchCache::default();
        stretch(&mut cache, &fixture.project, &fixture.sources);
        assert_eq!(cache.ready.len(), 1);
    }

    #[test]
    fn only_what_is_of_use_is_stretched() {
        let mut fixture = Fixture::new();
        let event = fixture.add(constant(8192, 8192, 120.0), 0.0, 80.0);
        let mut cache = StretchCache::default();
        // Looking for the right speed: nothing piles up.
        for step in 1..=8 {
            fixture.project.event_mut(event).unwrap().rate = 1.0 + 0.05 * f64::from(step);
            cache.prepare(&fixture.project, &fixture.sources, (Time::ZERO, Time::MAX));
            assert!(cache.pending.len() <= stretch_workers() && cache.is_busy());
        }
        while cache.is_busy() {
            thread::sleep(Duration::from_millis(1));
            cache.prepare(&fixture.project, &fixture.sources, (Time::from_secs(30), Time::from_secs(31)));
        }
        let ready: Vec<_> = cache.ready.keys().map(|key| (key.rate(), key.part)).collect();
        assert_eq!(ready, [(1.4, 1)]);
    }

    #[test]
    fn stretched_audio_is_redone_when_the_media_gets_another_file() {
        let mut fixture = Fixture::new();
        let event = fixture.add(constant(16_384, 16_384, 4.0), 0.0, 4.0);
        fixture.project.event_mut(event).unwrap().rate = 0.5;
        let source = fixture.project.event(event).unwrap().audio_source().unwrap();
        let mut cache = StretchCache::default();
        let level = |fixture: &Fixture, cache: &StretchCache| {
            let mut out = vec![0.0; 2];
            mix_block_with(&fixture.project, &fixture.sources, Some(cache), 1.0, 1.0 / RATE, &mut out);
            out[0]
        };
        stretch(&mut cache, &fixture.project, &fixture.sources);
        assert!((level(&fixture, &cache) - 0.5).abs() < 0.01);

        // The new file is being stretched: its own sound plays meanwhile, not the old one.
        fixture.sources.insert(source, constant(8192, 8192, 4.0));
        cache.prepare(&fixture.project, &fixture.sources, (Time::ZERO, Time::from_secs(8)));
        assert!((level(&fixture, &cache) - 0.25).abs() < 0.01);
        stretch(&mut cache, &fixture.project, &fixture.sources);
        assert_eq!(cache.ready.len(), 1);
        assert!((level(&fixture, &cache) - 0.25).abs() < 0.01);
    }

    #[test]
    fn stretched_audio_follows_the_source_offset_and_normal_speed_needs_none() {
        let mut fixture = Fixture::new();
        let event = fixture.add(tone(), 0.0, 4.0);
        let mut cache = StretchCache::default();
        stretch(&mut cache, &fixture.project, &fixture.sources);
        assert!(cache.ready.is_empty());

        // Half speed from 2.5 s: the tone stops at 3 s of source, one second in.
        {
            let event = fixture.project.event_mut(event).unwrap();
            event.rate = 0.5;
            event.source_offset = Time::from_millis(2500);
        }
        stretch(&mut cache, &fixture.project, &fixture.sources);
        let mut out = vec![0.0; (PCM_RATE as usize / 2) * 2];
        let level = |out: &[f32]| out.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        mix_block_with(&fixture.project, &fixture.sources, Some(&cache), 0.2, 1.0 / RATE, &mut out);
        assert!(level(&out) > 0.4 && (pitch(&out) - 440.0).abs() < 15.0, "{} Hz", pitch(&out));
        mix_block_with(&fixture.project, &fixture.sources, Some(&cache), 1.3, 1.0 / RATE, &mut out);
        assert!(level(&out) < 0.02, "level {}", level(&out));
    }

    #[test]
    fn reversed_events_play_their_source_backwards() {
        let mut fixture = Fixture::new();
        let event = fixture.add(ramp(10.0), 0.0, 10.0);
        ops::reverse_events(&mut fixture.project, &[event]).unwrap();

        assert!(near(fixture.left(1.0, 4)[0], 0.45));
        assert!(near(fixture.left(9.0, 4)[0], 0.05));
    }

    #[test]
    fn shuttle_speeds_and_reverse_playback_walk_the_timeline() {
        let mut fixture = Fixture::new();
        fixture.add(ramp(10.0), 0.0, 10.0);
        let frames = PCM_RATE as usize / 10;
        let left = |out: Vec<f32>| -> Vec<f32> { out.as_chunks::<2>().0.iter().map(|frame| frame[0]).collect() };

        // 0.1 s of output at 4x covers 0.4 s of timeline.
        let fast = left(fixture.mix(2.0, 4.0, frames));
        assert!(near(fast[0], 0.1) && near(fast[frames - 1], 0.12));

        // In reverse the same output walks back from the start position.
        let backwards = left(fixture.mix(2.0, -1.0, frames));
        assert!(near(backwards[0], 0.1) && near(backwards[frames - 1], 0.095));
    }

    #[test]
    fn events_without_decoded_audio_are_silent_and_the_sum_is_clipped() {
        let mut fixture = Fixture::new();
        let spec = EventSpec {
            name: "placeholder".into(),
            media: None,
            start: Time::ZERO,
            length: Time::from_secs(5),
            source_offset: Time::ZERO,
        };
        fixture.project.add_event(fixture.track, spec).unwrap();
        assert!(fixture.left(1.0, 16).iter().all(|sample| *sample == 0.0));

        // Three full-scale tracks at once.
        for name in ["Audio 2", "Audio 3", "Audio 4"] {
            let track = fixture.project.add_track(TrackKind::Audio, name);
            fixture.add_on(track, constant(32_767, 32_767, 10.0), 0.0, 5.0);
        }
        assert!(fixture.left(1.0, 16).iter().all(|sample| *sample == 1.0));
        // Or held under the ceiling of the master bus.
        fixture.project.master.limiter = vegars_core::MasterLimiter { enabled: true, ceiling_db: -6.0206 };
        let limited = fixture.left(1.0, 48_000);
        assert!(limited.iter().all(|sample| (0.4..0.502).contains(sample)));
        assert!(near(limited[47_999], 0.5));
    }

    #[test]
    fn no_sample_is_missed_far_along_the_timeline() {
        for (from, rate) in [(600.0, 48_000.0), (3600.0, 48_000.0), (1800.0, 44_100.0), (10_000.0, 48_000.0)] {
            let mut fixture = Fixture::new();
            fixture.add(constant(16_384, 16_384, 30.0), from, 30.0);
            let mut mixer = Mixer::new(rate as u32);
            // Even when the position is added up, as it used to be.
            let (step, mut position) = (1.0 / rate, from + 0.5);
            for block in 0..2000 {
                let mut out = vec![0.0; 512];
                mixer.mix(&fixture.project, &fixture.sources, None, position, step, &mut out);
                assert!(out.iter().all(|sample| near(*sample, 0.5)), "block {block} from {from} at {rate}");
                position += step * 256.0;
            }
        }
    }

    #[test]
    fn a_sound_keeps_its_treble_wherever_it_is() {
        // Every other sample: the highest pitch there is. At 29.97 frames per
        // second, a clip rarely starts on a whole sample. The second speed is
        // that of a clip stretched by its edge, then brought back.
        let samples: Vec<i16> = (0..96_000).flat_map(|n| [if n % 2 == 0 { 16_000 } else { -16_000 }; 2]).collect();
        let source = PcmStore::from_samples(&samples).snapshot();
        let mut fixture = Fixture::new();
        let start = Time::from_frames(7, vegars_core::FrameRate::NTSC_29_97).as_secs_f64();
        let event = fixture.add(source, start, 1.5);
        for (reversed, rate) in [(false, 1.0), (true, 1.0), (false, 1.0 - f64::EPSILON)] {
            let playing = fixture.project.event_mut(event).unwrap();
            (playing.reversed, playing.rate) = (reversed, rate);
            let heard = fixture.left(1.0, 512);
            assert!(heard.iter().all(|sample| (sample.abs() - 0.488).abs() < 0.01), "{:?}", &heard[..4]);
        }
    }

    #[test]
    fn a_stretched_sound_keeps_its_treble_wherever_it_is() {
        let mut seed = 1_u32;
        let noise = |_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            [((seed >> 16) / 3) as i16 - 10_922; 2]
        };
        let source = PcmStore::from_samples(&(0..192_000).flat_map(noise).collect::<Vec<_>>()).snapshot();
        for reversed in [false, true] {
            // Placed one frame after the other at 29.97 frames per second.
            let treble = [0, 1, 2, 3, 4].map(|frame| {
                let mut fixture = Fixture::new();
                let start = Time::from_frames(frame, vegars_core::FrameRate::NTSC_29_97).as_secs_f64();
                let event = fixture.add(source.clone(), start, 3.0);
                let playing = fixture.project.event_mut(event).unwrap();
                (playing.rate, playing.reversed) = (1.25, reversed);
                let mut cache = StretchCache::default();
                stretch(&mut cache, &fixture.project, &fixture.sources);
                let mut out = vec![0.0; 48_000];
                mix_block_with(&fixture.project, &fixture.sources, Some(&cache), 1.0, 1.0 / RATE, &mut out);
                // That of the difference between neighbours.
                (out.windows(3).map(|samples| (samples[2] - samples[0]).powi(2)).sum::<f32>() / 48_000.0).sqrt()
            });
            let most = treble.iter().copied().fold(0.0, f32::max);
            assert!(treble.iter().all(|level| *level > most * 0.95), "{treble:?}");
        }
    }
}
