//! Real-time audio output and master clock.
//!
//! Three parties share the work:
//!
//! - the **mixer thread** turns the project into samples ([`Mixer`]) and
//!   pushes them into a lock-free ring buffer. It may lock, allocate and
//!   read project data freely;
//! - the **audio callback** ([`Output::fill`]) only pops samples from the
//!   ring buffer and updates a few atomics: no lock, no allocation, no I/O;
//! - the **controller** ([`Core`], owned by the UI thread) sends commands to
//!   the mixer and reads the clock.
//!
//! The clock is the number of frames the callback has actually played since
//! playback (re)started. Every start, seek or stop opens a new *epoch*: the
//! callback drops whatever the ring buffer still holds from the previous one
//! and restarts its frame counter, so the position is always derived from
//! samples that really reached the audio device.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use serde::{Deserialize, Serialize};
use vegars_core::{AudioSource, Project, Time};

use crate::error::MediaError;
use crate::mixer::{Mixer, Sources, StretchCache};
use crate::pcm::PcmStore;

/// Frames mixed at a time: the granularity of level changes and of seeks.
const BLOCK_FRAMES: usize = 256;
/// Length of the ring buffer between the mixer and the callback, in seconds.
/// It bounds how late an edit made during playback is heard.
const RING_SECONDS: f64 = 0.08;
/// All the timeline: what is stretched in advance.
const WHOLE: (Time, Time) = (Time::ZERO, Time::MAX);

/// State shared between the mixer thread, the callback and the controller.
#[derive(Default)]
struct Shared {
    /// Current epoch, set by the mixer.
    epoch: AtomicU64,
    /// Epoch the callback is playing.
    callback_epoch: AtomicU64,
    /// Frames played by the callback in its epoch.
    frames_played: AtomicU64,
    /// Peak level of each channel since last read, as `f32` bits.
    peaks: [AtomicU32; 2],
}

enum Command {
    Project(Box<Project>, HashMap<AudioSource, Arc<PcmStore>>),
    Play { epoch: u64, from: f64, speed: f64 },
    Stop { epoch: u64 },
    Shutdown,
}

/// The audio callback side: owns the reading end of the ring buffer.
pub struct Output {
    consumer: rtrb::Consumer<f32>,
    shared: Arc<Shared>,
    epoch: u64,
    channels: usize,
}

impl Output {
    /// Fill a device buffer of interleaved samples. Real-time safe.
    pub fn fill<T: SizedSample + FromSample<f32>>(&mut self, data: &mut [T]) {
        let channels = self.channels.max(1);
        let current = self.shared.epoch.load(Ordering::Acquire);
        if current != self.epoch {
            // Playback restarted elsewhere: what is buffered is obsolete.
            let stale = self.consumer.slots();
            if let Ok(chunk) = self.consumer.read_chunk(stale) {
                chunk.commit_all();
            }
            self.epoch = current;
            self.shared.frames_played.store(0, Ordering::Release);
            self.shared.callback_epoch.store(current, Ordering::Release);
            data.fill(T::EQUILIBRIUM);
            return;
        }

        let wanted = data.len() / channels;
        let frames = wanted.min(self.consumer.slots() / 2);
        let mut peaks = [0.0_f32; 2];
        if let Ok(chunk) = self.consumer.read_chunk(frames * 2) {
            let (first, second) = chunk.as_slices();
            let mut samples = first.iter().chain(second).copied();
            for frame in data.chunks_mut(channels).take(frames) {
                let left = samples.next().unwrap_or(0.0);
                let right = samples.next().unwrap_or(0.0);
                peaks = [peaks[0].max(left.abs()), peaks[1].max(right.abs())];
                frame.fill(T::EQUILIBRIUM);
                if channels == 1 {
                    frame[0] = T::from_sample((left + right) * 0.5);
                } else {
                    frame[0] = T::from_sample(left);
                    frame[1] = T::from_sample(right);
                }
            }
            chunk.commit_all();
        }
        // Not enough was mixed in time: finish with silence rather than stale data.
        for frame in data.chunks_mut(channels).skip(frames) {
            frame.fill(T::EQUILIBRIUM);
        }
        for sample in &mut data[wanted * channels..] {
            *sample = T::EQUILIBRIUM;
        }
        self.shared.frames_played.fetch_add(frames as u64, Ordering::Release);
        for (slot, peak) in self.shared.peaks.iter().zip(peaks) {
            // For non-negative floats the bit patterns order like the values.
            slot.fetch_max(peak.to_bits(), Ordering::Relaxed);
        }
    }
}

/// Mixer thread: executes commands and keeps the ring buffer full while playing.
fn run_mixer(commands: Receiver<Command>, mut producer: rtrb::Producer<f32>, shared: Arc<Shared>, rate: u32) {
    let mut project: Option<Box<Project>> = None;
    let mut stores: HashMap<AudioSource, Arc<PcmStore>> = HashMap::new();
    let mut sources = Sources::new();
    let mut stretched = StretchCache::default();
    let mut mixer = Mixer::new(rate);
    // Where playback started on the timeline (seconds), seconds per output frame,
    // and frames mixed since. Adding up the seconds instead would drift.
    let mut playing: Option<(f64, f64, u64)> = None;
    let mut block = vec![0.0_f32; BLOCK_FRAMES * 2];

    loop {
        let command = if playing.is_some() {
            match commands.try_recv() {
                Ok(command) => Some(command),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Command::Shutdown),
            }
        } else if stretched.is_busy() {
            // Come back soon to stretch what is left.
            match commands.recv_timeout(Duration::from_millis(5)) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(Command::Shutdown),
            }
        } else {
            Some(commands.recv().unwrap_or(Command::Shutdown))
        };
        match command {
            Some(Command::Project(new_project, new_stores)) => {
                project = Some(new_project);
                stores = new_stores;
                sources = stores.iter().map(|(source, store)| (*source, store.snapshot())).collect();
            }
            Some(Command::Play { epoch, from, speed }) => {
                shared.epoch.store(epoch, Ordering::Release);
                // On a whole sample, for the sources to be played as they are.
                let from = (from * f64::from(rate)).round() / f64::from(rate);
                playing = Some((from, speed / f64::from(rate), 0));
            }
            Some(Command::Stop { epoch }) => {
                shared.epoch.store(epoch, Ordering::Release);
                playing = None;
            }
            Some(Command::Shutdown) => return,
            None => {}
        }

        let (Some((from, step, mixed)), Some(project)) = (playing.as_mut(), project.as_deref()) else {
            if playing.is_some() {
                thread::sleep(Duration::from_millis(2));
            } else if let Some(project) = project.as_deref() {
                // Stretch without waiting for playback.
                stretched.prepare(project, &sources, WHOLE);
            }
            continue;
        };
        // Nothing of the new epoch is pushed before the callback has dropped the
        // old one, or it would be dropped along with it and playback would run
        // ahead of the clock. A device can take long to ask for its first sound.
        let started = shared.callback_epoch.load(Ordering::Acquire) == shared.epoch.load(Ordering::Acquire);
        if !started || producer.slots() < block.len() {
            thread::sleep(Duration::from_millis(1));
            continue;
        }
        // Sources still being decoded grow: refresh the views that are behind.
        for (source, store) in &stores {
            if sources.get(source).is_none_or(|snapshot| snapshot.frames() != store.frames()) {
                sources.insert(*source, store.snapshot());
            }
        }
        stretched.prepare(project, &sources, WHOLE);
        let position = *from + *step * *mixed as f64;
        mixer.mix(project, &sources, Some(&stretched), position, *step, &mut block);
        if let Ok(mut chunk) = producer.write_chunk(block.len()) {
            let (first, second) = chunk.as_mut_slices();
            let split = first.len();
            first.copy_from_slice(&block[..split]);
            second.copy_from_slice(&block[split..]);
            chunk.commit_all();
        }
        *mixed += BLOCK_FRAMES as u64;
    }
}

/// Controller of the mixer thread and reader of the master clock. Does not
/// depend on an audio device, which makes the whole engine testable.
pub struct Core {
    commands: Sender<Command>,
    shared: Arc<Shared>,
    rate: u32,
    epoch: u64,
    /// Start position and signed speed of the current playback.
    anchor: Option<(Time, f64)>,
    mixer: Option<JoinHandle<()>>,
}

impl Core {
    /// Start a mixer thread producing stereo audio at `rate` for a device
    /// with `channels` channels. The returned [`Output`] goes to the audio callback.
    pub fn start(rate: u32, channels: usize) -> (Self, Output) {
        let capacity = ((f64::from(rate) * RING_SECONDS) as usize).max(BLOCK_FRAMES * 4) * 2;
        let (producer, consumer) = rtrb::RingBuffer::new(capacity);
        let shared = Arc::new(Shared::default());
        let (commands, receiver) = crossbeam_channel::unbounded();
        let mixer_shared = Arc::clone(&shared);
        let mixer = thread::Builder::new()
            .name("vegars-mixer".to_owned())
            .spawn(move || run_mixer(receiver, producer, mixer_shared, rate))
            .ok();
        let output = Output { consumer, shared: Arc::clone(&shared), epoch: 0, channels };
        (Self { commands, shared, rate, epoch: 0, anchor: None, mixer }, output)
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn send(&self, command: Command) {
        // The mixer only goes away when the core is dropped.
        let _ = self.commands.send(command);
    }

    /// Give the mixer the project to play and the decoded audio of its media.
    pub fn set_project(&self, project: Project, stores: HashMap<AudioSource, Arc<PcmStore>>) {
        self.send(Command::Project(Box::new(project), stores));
    }

    /// Start, or restart, playback from `from` at the signed `speed`.
    pub fn play(&mut self, from: Time, speed: f64) {
        self.epoch += 1;
        self.anchor = Some((from, speed));
        self.send(Command::Play { epoch: self.epoch, from: from.as_secs_f64(), speed });
    }

    /// Stop playback and return the position reached.
    pub fn stop(&mut self) -> Option<Time> {
        let position = self.position();
        self.epoch += 1;
        self.anchor = None;
        self.send(Command::Stop { epoch: self.epoch });
        position
    }

    pub fn is_playing(&self) -> bool {
        self.anchor.is_some()
    }

    /// Signed playback speed, `0.0` when stopped.
    pub fn speed(&self) -> f64 {
        self.anchor.map_or(0.0, |(_, speed)| speed)
    }

    /// Position playback started from, if playing.
    pub fn origin(&self) -> Option<Time> {
        self.anchor.map(|(from, _)| from)
    }

    /// Current position according to the audio actually played, if playing.
    pub fn position(&self) -> Option<Time> {
        let (from, speed) = self.anchor?;
        if self.shared.callback_epoch.load(Ordering::Acquire) != self.epoch {
            // The device has not started on this playback yet.
            return Some(from);
        }
        let frames = self.shared.frames_played.load(Ordering::Acquire);
        Some(from + Time::from_secs_f64(frames as f64 / f64::from(self.rate) * speed))
    }

    /// Peak level of each channel played since the last call.
    pub fn take_peaks(&self) -> [f32; 2] {
        [0, 1].map(|channel| f32::from_bits(self.shared.peaks[channel].swap(0, Ordering::Relaxed)))
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.send(Command::Shutdown);
        if let Some(mixer) = self.mixer.take() {
            let _ = mixer.join();
        }
    }
}

/// A device the sound can be played on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputDevice {
    /// What the system knows it by, from one session to the next.
    pub id: String,
    /// What the user knows it by.
    pub name: String,
}

/// The devices the sound can be played on now.
pub fn output_devices() -> Vec<OutputDevice> {
    let devices = cpal::default_host().output_devices().into_iter().flatten();
    let known = devices.filter_map(|device| {
        let name = device.description().ok()?.name().to_owned();
        Some(OutputDevice { id: device.id().ok()?.to_string(), name })
    });
    known.collect()
}

/// Whether `wanted` is among the devices the sound can be played on now.
pub fn is_plugged_in(wanted: &OutputDevice) -> bool {
    let devices = cpal::default_host().output_devices().into_iter().flatten();
    devices.filter_map(|device| device.id().ok()).any(|id| id.to_string() == wanted.id)
}

/// The audio engine: a [`Core`] playing through an output device.
pub struct AudioEngine {
    core: Core,
    /// Set by the device thread when it will not play any more.
    lost: Arc<AtomicBool>,
    /// Keeps the device stream alive.
    _stream: cpal::Stream,
}

impl AudioEngine {
    /// Open an output device, the default one of the system for `None`, and
    /// start the mixer.
    pub fn open(device: Option<&OutputDevice>) -> Result<Self, MediaError> {
        let unavailable = |error: &dyn std::fmt::Display| MediaError::AudioOutput(error.to_string());
        let host = cpal::default_host();
        let device = match device {
            Some(chosen) => chosen.id.parse().ok().and_then(|id| host.device_by_id(&id)),
            None => host.default_output_device(),
        };
        let device = device.ok_or_else(|| unavailable(&"no output device"))?;
        let supported = device.default_output_config().map_err(|error| unavailable(&error))?;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let (core, output) = Core::start(config.sample_rate, usize::from(config.channels));
        let lost = Arc::new(AtomicBool::new(false));

        let on_loss = Arc::clone(&lost);
        let stream = match format {
            SampleFormat::F32 => build_stream::<f32>(&device, config, output, on_loss),
            SampleFormat::I16 => build_stream::<i16>(&device, config, output, on_loss),
            SampleFormat::U16 => build_stream::<u16>(&device, config, output, on_loss),
            SampleFormat::I32 => build_stream::<i32>(&device, config, output, on_loss),
            other => Err(MediaError::AudioOutput(format!("unsupported sample format {other}"))),
        }?;
        stream.play().map_err(|error| unavailable(&error))?;
        Ok(Self { core, lost, _stream: stream })
    }

    pub fn core(&self) -> &Core {
        &self.core
    }

    pub fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    /// Whether the device has gone, or is no longer the default one it was
    /// opened as: nothing is heard until another engine is opened.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }
}

/// Whether nothing more is played after an error of the device thread.
fn ends_playback(error: ErrorKind) -> bool {
    !matches!(error, ErrorKind::Xrun | ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged)
}

fn build_stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut output: Output,
    lost: Arc<AtomicBool>,
) -> Result<cpal::Stream, MediaError> {
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| output.fill(data),
            // Reported by the device thread.
            move |error| {
                tracing::error!(%error, "audio output");
                if ends_playback(error.kind()) {
                    lost.store(true, Ordering::Release);
                }
            },
            None,
        )
        .map_err(|error| MediaError::AudioOutput(error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use vegars_core::{EventSpec, TrackKind};

    use super::*;
    use crate::pcm::PCM_RATE;

    const RATE: u32 = PCM_RATE;

    /// A project with one 10 s event whose left channel is 0.5 and right -0.25.
    fn project() -> (Project, HashMap<AudioSource, Arc<PcmStore>>) {
        let mut project = Project::new("engine");
        let track = project.add_track(TrackKind::Audio, "Audio 1");
        let media = project.add_media("tone.wav", Time::from_secs(10), None, None);
        let spec = EventSpec {
            name: "tone".into(),
            media: Some(media),
            start: Time::ZERO,
            length: Time::from_secs(10),
            source_offset: Time::ZERO,
        };
        project.add_event(track, spec).unwrap();
        let store = PcmStore::from_samples(&[16_384, -8192].repeat(RATE as usize * 10));
        (project, HashMap::from([(AudioSource::main(media), Arc::new(store))]))
    }

    /// Call the output like a device would until `frames` frames were played
    /// (not counting silence), and return everything it produced.
    fn pump(output: &mut Output, core: &Core, frames: u64) -> Vec<f32> {
        let mut played = Vec::new();
        let mut buffer = [0.0_f32; 256];
        let deadline = Instant::now() + Duration::from_secs(10);
        let frames_now = || core.shared.frames_played.load(Ordering::Acquire);
        let synced = || core.shared.callback_epoch.load(Ordering::Acquire) == core.epoch;
        while !(synced() && frames_now() >= frames) {
            assert!(Instant::now() < deadline, "the engine produced no audio");
            output.fill(&mut buffer);
            played.extend_from_slice(&buffer);
            thread::sleep(Duration::from_millis(1));
        }
        played
    }

    #[test]
    fn the_clock_follows_the_frames_actually_played() {
        let (mut core, mut output) = Core::start(RATE, 2);
        let (project, stores) = project();
        core.set_project(project, stores);
        assert_eq!(core.position(), None);

        core.play(Time::from_secs(2), 1.0);
        assert_eq!(core.position(), Some(Time::from_secs(2)));
        let played = pump(&mut output, &core, 4800);

        let frames = core.shared.frames_played.load(Ordering::Acquire);
        let expected = Time::from_secs(2) + Time::from_secs_f64(frames as f64 / f64::from(RATE));
        assert_eq!(core.position(), Some(expected));
        assert!(frames >= 4800);
        // The event was heard, on the right channels.
        assert!(played
            .as_chunks::<2>()
            .0
            .iter()
            .any(|frame| (frame[0] - 0.5).abs() < 1e-3 && (frame[1] + 0.25).abs() < 1e-3));
        let peaks = core.take_peaks();
        assert!((peaks[0] - 0.5).abs() < 1e-3 && (peaks[1] - 0.25).abs() < 1e-3);
        assert_eq!(core.take_peaks(), [0.0, 0.0]);
    }

    #[test]
    fn speed_and_direction_scale_the_clock() {
        let (mut core, mut output) = Core::start(RATE, 2);
        let (project, stores) = project();
        core.set_project(project, stores);

        core.play(Time::from_secs(5), -2.0);
        pump(&mut output, &core, 2400);

        let frames = core.shared.frames_played.load(Ordering::Acquire);
        let expected = Time::from_secs(5) - Time::from_secs_f64(frames as f64 / f64::from(RATE) * 2.0);
        assert_eq!(core.position(), Some(expected));
        assert_eq!(core.speed(), -2.0);
        assert_eq!(core.origin(), Some(Time::from_secs(5)));
    }

    #[test]
    fn stopping_silences_the_output_and_restarting_resets_the_clock() {
        let (mut core, mut output) = Core::start(RATE, 2);
        let (project, stores) = project();
        core.set_project(project, stores);
        core.play(Time::from_secs(1), 1.0);
        pump(&mut output, &core, 2400);

        let stopped_at = core.stop().unwrap();
        assert!(stopped_at > Time::from_secs(1));
        assert!(!core.is_playing());
        assert_eq!(core.position(), None);
        // Once the stop has reached the callback, only silence comes out.
        thread::sleep(Duration::from_millis(50));
        let mut buffer = [1.0_f32; 256];
        output.fill(&mut buffer);
        output.fill(&mut buffer);
        assert!(buffer.iter().all(|sample| *sample == 0.0));

        core.play(Time::from_secs(8), 1.0);
        assert_eq!(core.position(), Some(Time::from_secs(8)));
        pump(&mut output, &core, 480);
        let position = core.position().unwrap();
        assert!(position > Time::from_secs(8) && position < Time::from_secs(9));
    }

    #[test]
    fn a_device_slow_to_start_keeps_the_sound_on_the_clock() {
        let (mut core, mut output) = Core::start(RATE, 2);
        let (mut project, mut stores) = project();
        project.master.limiter.enabled = false;
        // The value of a sample tells where it is: one step every 24 frames.
        let ramp: Vec<i16> = (0..RATE as usize * 10).flat_map(|n| [(n / 24) as i16; 2]).collect();
        stores.values_mut().for_each(|store| *store = Arc::new(PcmStore::from_samples(&ramp)));
        core.set_project(project, stores);
        core.play(Time::from_secs(5), 1.0);
        thread::sleep(Duration::from_millis(400));

        let heard = pump(&mut output, &core, 1);
        let first = heard.iter().find(|sample| **sample > 0.0).unwrap();
        let first = f64::from(first * 32_768.0) * 24.0 / f64::from(RATE);
        assert!((first - 5.0).abs() < 0.001, "{first} s is heard first");
    }

    #[test]
    fn mono_and_multichannel_devices_are_fed_correctly() {
        let (mut core, mut output) = Core::start(RATE, 1);
        let (project, stores) = project();
        core.set_project(project, stores);
        core.play(Time::from_secs(1), 1.0);
        let mono = pump(&mut output, &core, 1024);
        // Mono output is the average of both channels: (0.5 - 0.25) / 2.
        assert!(mono.iter().any(|sample| (sample - 0.125).abs() < 1e-3));

        let (mut core, mut output) = Core::start(RATE, 4);
        let (project, stores) = self::project();
        core.set_project(project, stores);
        core.play(Time::from_secs(1), 1.0);
        let surround = pump(&mut output, &core, 256);
        assert!(surround.as_chunks::<4>().0.iter().all(|frame| frame[2] == 0.0 && frame[3] == 0.0));
        assert!(surround.as_chunks::<4>().0.iter().any(|frame| (frame[0] - 0.5).abs() < 1e-3));
    }

    #[test]
    fn an_empty_ring_buffer_yields_silence_not_garbage() {
        let (_core, mut output) = Core::start(RATE, 2);
        let mut buffer = [0.7_f32; 64];
        output.fill(&mut buffer);
        assert!(buffer.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn a_device_that_goes_ends_playback_but_a_late_block_does_not() {
        assert!(ends_playback(ErrorKind::DeviceNotAvailable) && ends_playback(ErrorKind::StreamInvalidated));
        assert!(!ends_playback(ErrorKind::Xrun) && !ends_playback(ErrorKind::RealtimeDenied));
    }

    #[test]
    fn listed_devices_can_be_opened_by_their_identifier() {
        // None on the machines that run the tests of the repository.
        for device in output_devices() {
            assert!(device.id.parse::<cpal::DeviceId>().is_ok(), "{device:?}");
            // It may be in use by another application.
            if let Ok(engine) = AudioEngine::open(Some(&device)) {
                assert!(!engine.is_lost());
            }
        }
        let gone = OutputDevice { id: "wasapi:unplugged".to_owned(), name: "Casque".to_owned() };
        assert!(AudioEngine::open(Some(&gone)).is_err());
    }
}
