//! The audio mix: turns a project and its decoded sources into output samples.
//!
//! [`mix_block`] is a pure function, so that everything the mixer has to get
//! right (levels, fades, crossfades, mute/solo, time-stretch, reverse) is
//! unit tested without an audio device. It runs on the mixer thread, never
//! in the audio callback.

use std::collections::HashMap;

use vegars_core::{event_gain_at, Event, MediaId, Project, Time, Track, TrackKind};

use crate::pcm::{PcmSnapshot, PCM_RATE};

/// Decoded audio of the media used by a project.
pub type Sources = HashMap<MediaId, PcmSnapshot>;

/// Level of `event` at `time`: envelope or gain, fades and crossfades.
/// Zero outside the event.
fn event_level(track: &Track, event: &Event, time: Time) -> f32 {
    if !event.contains(time) {
        return 0.0;
    }
    event_gain_at(track, event.id, time).unwrap_or(0.0) * event.level_at(time)
}

/// Left and right gains of a track: its level, balanced by its pan.
fn track_gains(track: &Track) -> [f32; 2] {
    let pan = track.pan.clamp(-1.0, 1.0);
    [track.level * (1.0 - pan).min(1.0), track.level * (1.0 + pan).min(1.0)]
}

/// Mix interleaved stereo frames into `out`.
///
/// The first frame is the mix at timeline position `start` (in seconds) and
/// each following frame is `step` seconds further: `step` is the playback
/// speed divided by the output sample rate, negative when playing in reverse.
/// Returns the peak level of each channel.
///
/// Event levels are evaluated at both ends of the block and interpolated in
/// between, which also smooths the entry and exit of events over one block.
pub fn mix_block(project: &Project, sources: &Sources, start: f64, step: f64, out: &mut [f32]) -> [f32; 2] {
    out.fill(0.0);
    let frames = out.len() / 2;
    if frames == 0 {
        return [0.0; 2];
    }
    let end = start + step * frames as f64;
    let (low, high) = (start.min(end), start.max(end));
    let (start_time, end_time) = (Time::from_secs_f64(start), Time::from_secs_f64(end));

    let any_solo = project.tracks.iter().any(|track| track.kind == TrackKind::Audio && track.solo);
    let audible = project
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio && !track.mute && (!any_solo || track.solo));

    for track in audible {
        let gains = track_gains(track);
        for event in &track.events {
            let (event_start, event_end) = (event.start.as_secs_f64(), event.end().as_secs_f64());
            if event_end <= low || event_start >= high {
                continue;
            }
            let Some(source) = event.media.and_then(|media| sources.get(&media)) else { continue };
            let level_start = event_level(track, event, start_time);
            let level_end = event_level(track, event, end_time);
            if level_start == 0.0 && level_end == 0.0 {
                continue;
            }
            let source_offset = event.source_offset.as_secs_f64();
            for (index, frame) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let time = start + step * index as f64;
                if time < event_start || time >= event_end {
                    continue;
                }
                let elapsed = if event.reversed { event_end - time } else { time - event_start };
                let position = (source_offset + elapsed * event.rate) * f64::from(PCM_RATE);
                let progress = index as f32 / frames as f32;
                let level = level_start + (level_end - level_start) * progress;
                let [left, right] = source.sample(position);
                frame[0] += left * level * gains[0];
                frame[1] += right * level * gains[1];
            }
        }
    }

    let mut peaks = [0.0_f32; 2];
    for frame in out.as_chunks_mut::<2>().0 {
        for (sample, peak) in frame.iter_mut().zip(&mut peaks) {
            *peak = peak.max(sample.abs());
            // The sum of several tracks can exceed full scale: clip rather than wrap.
            *sample = sample.clamp(-1.0, 1.0);
        }
    }
    peaks
}

#[cfg(test)]
mod tests {
    use vegars_core::{ops, EventId, EventSpec, TrackId};

    use super::*;
    use crate::pcm::PcmStore;

    const RATE: f64 = PCM_RATE as f64;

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
            let track = project.add_track(TrackKind::Audio, "Audio 1");
            Self { project, sources: Sources::new(), track }
        }

        /// Add an event playing `source` on `track`.
        fn add_on(&mut self, track: TrackId, source: PcmSnapshot, start: f64, length: f64) -> EventId {
            let media = self.project.add_media(format!("{}.wav", self.sources.len()), Time::from_secs(60), None, None);
            self.sources.insert(media, source);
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
    fn peaks_are_reported_per_channel() {
        let mut fixture = Fixture::new();
        fixture.add(constant(16_384, -8192, 10.0), 0.0, 5.0);
        let mut out = vec![0.0; 128];
        let peaks = mix_block(&fixture.project, &fixture.sources, 1.0, 1.0 / RATE, &mut out);
        assert!(near(peaks[0], 0.5) && near(peaks[1], 0.25));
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
        let mut out = vec![0.0; 16];
        let peaks = mix_block(&fixture.project, &fixture.sources, 1.0, 1.0 / RATE, &mut out);
        assert!(out.iter().all(|sample| *sample == 1.0));
        assert!(peaks[0] > 1.0);
    }
}
