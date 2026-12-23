//! The audio engine as playback clock: the position comes from the samples
//! the audio device has actually played.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use vegars_core::{AudioSource, Project, Time};
use vegars_media::{AudioEngine, MediaError, MediaLibrary, OutputDevice, PcmStore};

use crate::transport::Clock;

pub struct AudioClock {
    engine: AudioEngine,
    /// What the mixer was last given.
    sent: Option<(Project, AudioStores)>,
}

/// The decoded audio of the media of a project.
type AudioStores = HashMap<AudioSource, Arc<PcmStore>>;

impl AudioClock {
    /// Open an audio output device, the default one for `None`.
    pub fn open(device: Option<&OutputDevice>) -> Result<Self, MediaError> {
        Ok(Self { engine: AudioEngine::open(device)?, sent: None })
    }
}

/// Whether two projects share the very same tracks. Tracks are
/// copy-on-write, so any edit made since `a` was cloned shows up here
/// without comparing a single event.
pub fn same_tracks(a: &Project, b: &Project) -> bool {
    a.tracks.len() == b.tracks.len() && a.tracks.iter().zip(&b.tracks).all(|(x, y)| Arc::ptr_eq(x, y))
}

/// Decoded audio available for the media of `project`: each stream, and the
/// main one under its own key for the events that do not name a stream.
pub fn audio_sources(project: &Project, library: &MediaLibrary) -> AudioStores {
    let mut sources = HashMap::new();
    for media in &project.media {
        let Some(asset) = library.get(&media.path) else { continue };
        for stream in std::iter::once(None).chain(asset.audio.iter().map(|audio| Some(audio.stream))) {
            if let Some(audio) = asset.audio_stream(stream) {
                sources.insert(AudioSource { media: media.id, stream }, Arc::clone(&audio.pcm));
            }
        }
    }
    sources
}

/// Whether two sets of decoded audio are the same, file for file: a media
/// can keep its place in the project and be given another file.
fn same_stores(a: &AudioStores, b: &AudioStores) -> bool {
    a.len() == b.len() && a.iter().all(|(source, store)| b.get(source).is_some_and(|other| Arc::ptr_eq(store, other)))
}

impl Clock for AudioClock {
    fn is_playing(&self) -> bool {
        self.engine.core().is_playing()
    }

    fn rate(&self) -> f64 {
        self.engine.core().speed()
    }

    fn origin(&self) -> Option<Time> {
        self.engine.core().origin()
    }

    fn position(&self, _now: Instant) -> Option<Time> {
        self.engine.core().position()
    }

    fn start(&mut self, _now: Instant, from: Time, rate: f64) {
        self.engine.core_mut().play(from, rate);
    }

    fn stop(&mut self, _now: Instant) -> Option<Time> {
        self.engine.core_mut().stop()
    }

    fn levels(&self) -> Option<[f32; 2]> {
        Some(self.engine.core().take_peaks())
    }

    fn is_lost(&self) -> bool {
        self.engine.is_lost()
    }

    fn sync(&mut self, _now: Instant, project: &Project, library: &MediaLibrary) {
        let sources = audio_sources(project, library);
        let up_to_date = self.sent.as_ref().is_some_and(|(sent, stores)| {
            same_tracks(sent, project) && sent.master == project.master && same_stores(stores, &sources)
        });
        if !up_to_date {
            self.sent = Some((project.clone(), sources.clone()));
            self.engine.core().set_project(project.clone(), sources);
        }
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::{EventSpec, TrackKind};

    use super::*;

    #[test]
    fn any_edit_makes_the_tracks_differ() {
        let mut project = Project::new("test");
        let track = project.add_track(TrackKind::Audio, "Audio 1");
        let snapshot = project.clone();
        assert!(same_tracks(&snapshot, &project));

        project.track_mut(track).unwrap().level = 0.5;
        assert!(!same_tracks(&snapshot, &project));

        let snapshot = project.clone();
        let spec = EventSpec {
            name: "clip".into(),
            media: None,
            start: Time::ZERO,
            length: Time::from_secs(1),
            source_offset: Time::ZERO,
        };
        project.add_event(track, spec).unwrap();
        assert!(!same_tracks(&snapshot, &project));

        let snapshot = project.clone();
        project.add_track(TrackKind::Audio, "Audio 2");
        assert!(!same_tracks(&snapshot, &project));
    }

    #[test]
    fn another_file_for_the_same_media_is_noticed() {
        let mut project = Project::new("test");
        let source = AudioSource::main(project.add_media("voix.wav", Time::from_secs(1), None, None));
        let stores = AudioStores::from([(source, Arc::default())]);
        assert!(same_stores(&stores, &stores.clone()));
        assert!(!same_stores(&stores, &AudioStores::from([(source, Arc::default())])));
        assert!(!same_stores(&stores, &AudioStores::new()));
    }

    #[test]
    fn only_decoded_media_are_audio_sources() {
        let mut project = Project::new("test");
        project.add_media("Z:/vegars/not-imported.wav", Time::from_secs(1), None, None);
        let library = MediaLibrary::new();
        assert!(audio_sources(&project, &library).is_empty());
    }
}
