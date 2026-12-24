//! Offline rendering: the project composited frame by frame, mixed and
//! encoded to an MP4 file.
//!
//! The export uses the same compositor passes and the same audio mixer as
//! playback. Unlike playback it waits for every frame it needs, so nothing
//! is ever skipped. It runs on its own thread; progress and cancellation go
//! through atomics, so the interface stays responsive.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use vegars_core::{AudioSource, FrameRate, MediaId, Project, Time};
use vegars_media::mixer::{Mixer, Sources, StretchCache};
use vegars_media::{
    ExportSettings, FramePool, MediaError, Mp4Encoder, Nv12Picture, PcmStore, VideoFrame, EXPORT_AUDIO_RATE,
};

use crate::compositor::{Compositor, FrameSource};
use crate::scene::{build_scene, visible_tracks};

mod loudness;

/// Pictures waiting for the encoder.
const STEPS_AHEAD: usize = 3;

/// A named choice of frame size, frame rate and bit rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preset {
    pub name: &'static str,
    /// Longest and shortest sides the frame has to fit in, in pixels; `None`
    /// keeps the size of the project. The shape is always that of the project:
    /// another one would frame every picture differently from the preview.
    pub fits: Option<(u32, u32)>,
    /// Frame rate; `None` keeps the frame rate of the project.
    pub frame_rate: Option<FrameRate>,
}

pub const PRESETS: [Preset; 5] = [
    Preset { name: "1080p 60 i/s", fits: Some((1920, 1080)), frame_rate: Some(FrameRate::FPS_60) },
    Preset { name: "1080p 30 i/s", fits: Some((1920, 1080)), frame_rate: Some(FrameRate::FPS_30) },
    Preset { name: "1080p 25 i/s", fits: Some((1920, 1080)), frame_rate: Some(FrameRate::FPS_25) },
    Preset { name: "720p", fits: Some((1280, 720)), frame_rate: None },
    Preset { name: "Source (réglages du projet)", fits: None, frame_rate: None },
];

impl Preset {
    /// Encoder settings of this preset for `project`, with the encoder that
    /// works everywhere. The video bit rate follows the amount of pixels per
    /// second (about 0.1 bit per pixel).
    pub fn settings(&self, project: &Project) -> ExportSettings {
        let (width, height) = (project.settings.width, project.settings.height);
        let scale = self.fits.map_or(1.0, |(long, short)| {
            let ratio = |wanted: u32, side: u32| f64::from(wanted) / f64::from(side.max(1));
            ratio(long, width.max(height)).min(ratio(short, width.min(height)))
        });
        // Encoders need even dimensions.
        let even = |side: u32| ((f64::from(side) * scale / 2.0 + 1e-6) as u32).max(1) * 2;
        let (width, height) = (even(width), even(height));
        let frame_rate = self.frame_rate.unwrap_or(project.settings.frame_rate);
        let pixels_per_second = f64::from(width) * f64::from(height) * frame_rate.as_f64();
        let video_bitrate = (pixels_per_second * 0.1).clamp(1_000_000.0, 40_000_000.0) as usize;
        ExportSettings {
            width,
            height,
            frame_rate,
            encoder: vegars_media::encoders::FALLBACK,
            rate: vegars_media::RateControl::Bitrate(video_bitrate),
            audio_bitrate: 192_000,
            audio_rate: project.settings.sample_rate,
        }
    }
}

/// Everything an export needs: it works on its own copy of the project.
pub struct ExportRequest {
    pub path: PathBuf,
    pub settings: ExportSettings,
    /// Part of the timeline to render: `start..end`.
    pub range: (Time, Time),
    pub project: Project,
    /// Decoded audio of the media of the project.
    pub audio: HashMap<AudioSource, Arc<PcmStore>>,
    /// Files of the project that were already gone when the render was asked for:
    /// the user agreed to do without them. One that goes later is an error.
    pub missing: Vec<PathBuf>,
}

impl ExportRequest {
    /// Number of video frames the export will write.
    pub fn frame_count(&self) -> u64 {
        // In whole numbers: one more would show what comes after the range.
        let length = (self.range.1 - self.range.0).max(Time::ZERO);
        let whole = length.to_frames(self.settings.frame_rate);
        // Some rates have frames that are not a whole number of ticks.
        let covers_all = Time::from_frames(whole, self.settings.frame_rate) + Time::from_ticks(1) >= length;
        (whole + i64::from(!covers_all)).max(0) as u64
    }
}

/// Shared between an export and whoever watches it.
#[derive(Default)]
pub struct Progress {
    /// The loudness is being measured: no frame comes out yet.
    measuring: AtomicBool,
    frames_done: AtomicU64,
    frames_total: AtomicU64,
    cancelled: AtomicBool,
    /// The video encoder in use, once the export has started.
    encoder: OnceLock<vegars_media::VideoEncoder>,
}

impl Progress {
    /// Fraction of the export done, `0.0..=1.0`.
    pub fn fraction(&self) -> f32 {
        let total = self.frames_total.load(Ordering::Relaxed);
        if total == 0 {
            return 0.0;
        }
        (self.frames_done.load(Ordering::Relaxed) as f32 / total as f32).min(1.0)
    }

    pub fn frames(&self) -> (u64, u64) {
        (self.frames_done.load(Ordering::Relaxed), self.frames_total.load(Ordering::Relaxed))
    }

    /// The video encoder in use, once known. It is not the one asked for when
    /// that one does not work.
    pub fn encoder(&self) -> Option<vegars_media::VideoEncoder> {
        self.encoder.get().copied()
    }

    /// Ask the export to stop; it deletes the unfinished file.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// Whether the export is still measuring its loudness.
    pub fn is_measuring(&self) -> bool {
        self.measuring.load(Ordering::Relaxed)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// How an export ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Finished,
    Cancelled,
    Failed(String),
}

/// Frames for the compositor, decoded on demand and waited for.
struct BlockingFrames<'a> {
    project: &'a Project,
    pool: FramePool,
}

impl FrameSource for BlockingFrames<'_> {
    fn frame(&mut self, media: MediaId, source: Time, _reversed: bool) -> Option<Arc<VideoFrame>> {
        self.pool.frame(&self.project.media(media)?.path, source)
    }

    fn next_picture(&mut self) {
        self.pool.next_picture();
    }
}

/// Render `request` to its file. Blocks until done, cancelled or failed.
pub fn export(device: wgpu::Device, queue: wgpu::Queue, request: &ExportRequest, progress: &Progress) -> Outcome {
    let total = request.frame_count();
    progress.frames_total.store(total, Ordering::Relaxed);
    progress.frames_done.store(0, Ordering::Relaxed);
    if total == 0 {
        return Outcome::Failed("rien à rendre : la plage est vide".to_owned());
    }
    // To be known now rather than once everything is rendered. Giving a file the
    // name it has does nothing, and fails if it could not be replaced.
    if request.path.exists() && std::fs::rename(&request.path, &request.path).is_err() {
        let name = request.path.file_name().unwrap_or_default().to_string_lossy();
        return Outcome::Failed(format!("{name} est ouvert, ici ou dans une autre application : changez de nom"));
    }
    let unfinished = unfinished_path(&request.path);
    let outcome = match guarded(|| render_to_file(device, queue, request, &unfinished, progress, total)) {
        Ok(true) => Outcome::Finished,
        Ok(false) => Outcome::Cancelled,
        Err(error) => Outcome::Failed(error),
    };
    if outcome != Outcome::Finished {
        // Do not leave a truncated file behind.
        let _ = std::fs::remove_file(&unfinished);
        return outcome;
    }
    match std::fs::rename(&unfinished, &request.path) {
        Ok(()) => Outcome::Finished,
        // Hours of work, maybe: they are not thrown away.
        Err(error) => Outcome::Failed(format!(
            "{} ne peut pas être remplacé ({error}). Le rendu complet est dans {}",
            request.path.display(),
            unfinished.display()
        )),
    }
}

/// Do `work`, a panic being an error like any other: nobody would hear of it
/// otherwise, and the render would seem to go on for ever.
fn guarded<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|panic| {
        let told = panic.downcast_ref::<String>().map(String::as_str).or(panic.downcast_ref::<&str>().copied());
        Err(format!("erreur inattendue : {}", told.unwrap_or("inconnue")))
    })
}

/// Where a render is written until it is complete: what was at `path` before
/// is only replaced then.
fn unfinished_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

/// A picture and the sound that goes with it, on their way to the encoder.
#[derive(Default)]
struct Step {
    luma: Vec<u8>,
    chroma: Vec<u8>,
    stride: usize,
    sound: Vec<f32>,
}

impl Step {
    fn copy_picture(&mut self, picture: &Nv12Picture<'_>) {
        for (copy, plane) in [(&mut self.luma, picture.luma), (&mut self.chroma, picture.chroma)] {
            copy.clear();
            copy.extend_from_slice(plane);
        }
        self.stride = picture.stride;
    }
}

/// Encode `steps` as they come, and give them back to be filled again. Returns
/// the encoder once there are no more, for its file to be finished.
fn encode(
    mut encoder: Mp4Encoder,
    (width, height): (u32, u32),
    steps: &Receiver<Step>,
    used: &Sender<Step>,
    progress: &Progress,
) -> Result<Mp4Encoder, MediaError> {
    for step in steps {
        let Step { luma, chroma, stride, sound } = &step;
        encoder.write_video(&Nv12Picture { width, height, luma, chroma, stride: *stride })?;
        encoder.write_audio(sound)?;
        progress.frames_done.fetch_add(1, Ordering::Relaxed);
        // Nobody needs it any more at the end.
        let _ = used.send(step);
    }
    Ok(encoder)
}

/// `Ok(false)` when cancelled.
fn render_to_file(
    device: wgpu::Device,
    queue: wgpu::Queue,
    request: &ExportRequest,
    path: &Path,
    progress: &Progress,
    total: u64,
) -> Result<bool, String> {
    let settings = request.settings;
    let encoder = Mp4Encoder::create(path, &settings).map_err(|error| error.to_string())?;
    let _ = progress.encoder.set(encoder.video_encoder());
    let mut compositor = Compositor::new(device.clone(), queue.clone());
    compositor.resize(settings.width, settings.height);
    compositor.set_shape(request.project.settings.width, request.project.settings.height);
    let mut readback = crate::readback::Nv12Readback::new(device, queue, (settings.width, settings.height));
    let mut frames = BlockingFrames { project: &request.project, pool: FramePool::default() };
    for path in &request.missing {
        frames.pool.do_without(path);
    }
    // A picture that is needed tells when its file is gone; a LUT does not.
    let events = visible_tracks(&request.project).flat_map(|track| &track.events);
    let rendered = events.filter(|event| event.start < request.range.1 && request.range.0 < event.end());
    let used = rendered.filter_map(|event| request.project.lut(event.fx.lut?.id));
    let gone = |path: &&PathBuf| !path.is_file() && !request.missing.contains(path);
    if let Some(path) = used.map(|lut| &lut.path).find(gone) {
        return Err(format!("{} est introuvable", path.display()));
    }
    let sources: Sources = request.audio.iter().map(|(source, store)| (*source, store.snapshot())).collect();
    // The export waits for every stretched sound: nothing is approximated.
    let mut stretched = StretchCache::default();
    // The limiter listens a little further than the range.
    let margin = Time::from_secs(1);
    let heard = (request.range.0 - margin, request.range.1 + margin);
    stretched.prepare(&request.project, &sources, heard);
    while stretched.is_busy() {
        if progress.is_cancelled() {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(5));
        stretched.prepare(&request.project, &sources, heard);
    }
    let blur_scale = settings.height as f32 / request.project.settings.height.max(1) as f32;
    let start = request.range.0;
    let sound_start = loudness::whole_sample(start);
    let audio_rate = f64::from(EXPORT_AUDIO_RATE);
    let mut project = request.project.clone();
    let mut gain = 1.0;
    if let Some(target) = project.master.loudness {
        project.master = loudness::normalised_master(project.master);
        progress.measuring.store(true, Ordering::Relaxed);
        let cancelled = || progress.is_cancelled();
        gain = loudness::normalising_gain(&project, &sources, &stretched, request.range, target, &cancelled);
        progress.measuring.store(false, Ordering::Relaxed);
    }
    let mut mixer = Mixer::new(EXPORT_AUDIO_RATE).with_gain(gain);
    let mut audio_written: u64 = 0;
    // The last picture can go past the end of the range. The sound stops there,
    // but it is not faded out for nothing: a loop has to go on from its end.
    let sound_length = ((request.range.1 - start).as_secs_f64() * audio_rate).round() as u64;
    let goes_past = (total as f64 / settings.frame_rate.as_f64() * audio_rate).round() as u64 > sound_length + 1;

    // The pictures are encoded a few frames after they are drawn, the time
    // for them to come back from the GPU. Encoding takes as long as all the
    // rest: it has its own thread.
    let encoded = thread::scope(|scope| {
        let (steps, received) = sync_channel(STEPS_AHEAD);
        let (used, free) = channel::<Step>();
        let size = (settings.width, settings.height);
        let encoding = scope.spawn(move || encode(encoder, size, &received, &used, progress));
        let mut drawn = 0;
        for index in 0..total {
            if progress.is_cancelled() {
                return Ok(None);
            }
            while drawn < total && !readback.is_full() {
                let time = start + Time::from_frames(drawn as i64, settings.frame_rate);
                compositor.render(&build_scene(&request.project, time), &mut frames, blur_scale);
                readback.push(&mut compositor);
                if let Some(failure) = frames.pool.take_failure() {
                    // Hours of black pictures would be worse than no file.
                    return Err(failure.to_string());
                }
                drawn += 1;
            }
            let mut step = free.try_recv().unwrap_or_default();
            readback.pop(|picture| step.copy_picture(&picture)).ok_or("the graphics device stopped responding")?;

            // The audio that goes with the frames written so far. Counting from
            // the start keeps sound and picture together at any frame rate.
            let audio_due = (((index + 1) as f64 / settings.frame_rate.as_f64()) * audio_rate).round() as u64;
            let samples = audio_due.saturating_sub(audio_written) as usize;
            step.sound.resize(samples * 2, 0.0);
            let block_start = sound_start + audio_written as f64 / audio_rate;
            let seconds = 1.0 / audio_rate;
            mixer.mix(&project, &sources, Some(&stretched), block_start, seconds, &mut step.sound);
            if goes_past {
                for (index, frame) in (audio_written..).zip(step.sound.as_chunks_mut::<2>().0) {
                    // Over a millisecond, not to end with a click.
                    let level = (sound_length.saturating_sub(index) as f32 / 48.0).min(1.0);
                    *frame = frame.map(|sample| sample * level);
                }
            }
            audio_written = audio_due;
            if steps.send(step).is_err() {
                // It failed: the reason is told below.
                break;
            }
        }
        drop(steps);
        let encoder = encoding.join().map_err(|_| "l'encodage s'est arrêté de façon inattendue")?;
        encoder.map(Some).map_err(|error| error.to_string())
    });
    match encoded? {
        Some(encoder) => encoder.finish().map(|()| true).map_err(|error| error.to_string()),
        None => Ok(false),
    }
}

/// An export running on its own thread.
pub struct ExportJob {
    pub path: PathBuf,
    progress: Arc<Progress>,
    outcome: Arc<Mutex<Option<Outcome>>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ExportJob {
    /// Start rendering `request`. `waker` is called when the export ends.
    pub fn start(
        device: wgpu::Device,
        queue: wgpu::Queue,
        request: ExportRequest,
        waker: impl Fn() + Send + 'static,
    ) -> Self {
        let progress = Arc::new(Progress::default());
        progress.frames_total.store(request.frame_count(), Ordering::Relaxed);
        let outcome = Arc::new(Mutex::new(None));
        let (thread_progress, thread_outcome) = (Arc::clone(&progress), Arc::clone(&outcome));
        let path = request.path.clone();
        let thread = thread::Builder::new()
            .name("vegars-export".to_owned())
            .spawn(move || {
                let result = export(device, queue, &request, &thread_progress);
                *thread_outcome.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                waker();
            })
            .ok();
        if thread.is_none() {
            let failed = Outcome::Failed("le rendu n'a pas pu démarrer".to_owned());
            *outcome.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(failed);
        }
        Self { path, progress, outcome, thread }
    }

    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    /// How the export ended, once it has.
    pub fn outcome(&self) -> Option<Outcome> {
        self.outcome.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }
}

impl Drop for ExportJob {
    fn drop(&mut self) {
        // Closing the application during an export stops it cleanly.
        self.progress.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use vegars_core::{ops, Channels, EventContent, EventSpec, TrackKind};
    use vegars_media::encoders::FALLBACK;
    use vegars_media::{probe, RateControl, VideoReader};

    use super::*;
    use crate::testutil::device;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vegars-export-{}-{name}", std::process::id()))
    }

    /// A 320x180 project: one second of red, then one second of blue, with a
    /// constant tone on the audio track for the first second and a half.
    fn request(name: &str) -> ExportRequest {
        let mut project = Project::new("export");
        project.settings.width = 320;
        project.settings.height = 180;
        project.settings.frame_rate = FrameRate::FPS_25;
        let video = project.add_track(TrackKind::Video, "V1");
        let audio = project.add_track(TrackKind::Audio, "A1");
        let red = EventContent::SolidColor { color: [255, 0, 0, 255] };
        let blue = EventContent::SolidColor { color: [0, 0, 255, 255] };
        ops::insert_generated(&mut project, video, "rouge", secs(0.0), secs(1.0), red).unwrap();
        ops::insert_generated(&mut project, video, "bleu", secs(1.0), secs(1.0), blue).unwrap();

        let media = project.add_media("tone.wav", secs(10.0), None, None);
        let spec = EventSpec {
            name: "tone".into(),
            media: Some(media),
            start: Time::ZERO,
            length: secs(1.5),
            source_offset: Time::ZERO,
        };
        project.add_event(audio, spec).unwrap();
        // A square wave at half scale: easy to recognise after encoding.
        let samples: Vec<i16> =
            (0..96_000).flat_map(|n| [if (n / 100) % 2 == 0 { 16_384 } else { -16_384 }; 2]).collect();
        let store = Arc::new(PcmStore::from_samples(&samples));

        ExportRequest {
            path: temp_path(name),
            settings: PRESETS[4].settings(&project),
            range: (Time::ZERO, secs(2.0)),
            project,
            audio: HashMap::from([(AudioSource::main(media), store)]),
            missing: Vec::new(),
        }
    }

    #[test]
    fn a_panic_is_a_failure_that_is_told() {
        assert_eq!(guarded(|| Ok(3)), Ok(3));
        let failed = guarded::<()>(|| panic!("la carte {}", "graphique"));
        assert_eq!(failed, Err("erreur inattendue : la carte graphique".to_owned()));
        assert_eq!(guarded::<()>(|| panic!("simple")), Err("erreur inattendue : simple".to_owned()));
    }

    #[test]
    fn a_range_of_whole_frames_gives_as_many() {
        let mut request = request("count.mp4");
        for rate in FrameRate::STANDARD {
            request.settings.frame_rate = rate;
            for start in [Time::ZERO, Time::from_frames(1234, rate)] {
                for count in 0..3000 {
                    request.range = (start, start + Time::from_frames(count, rate));
                    // From one frame to another, wherever they are.
                    let to = Time::from_frames(start.to_frames(rate) + count, rate);
                    assert_eq!(request.frame_count(), count as u64, "{count} at {rate:?}");
                    request.range = (start, to);
                    assert_eq!(request.frame_count(), count as u64, "{count} at {rate:?} from {start:?}");
                }
            }
            // A part of a frame needs one.
            request.range = (Time::ZERO, Time::from_frames(10, rate) + Time::from_millis(5));
            assert_eq!(request.frame_count(), 11);
        }
    }

    #[test]
    fn presets_give_even_sizes_and_sensible_bit_rates() {
        let mut project = Project::new("presets");
        project.settings.width = 1279;
        project.settings.height = 721;
        project.settings.frame_rate = FrameRate::NTSC_29_97;

        let source = PRESETS[4].settings(&project);
        assert_eq!((source.width, source.height, source.frame_rate), (1278, 720, FrameRate::NTSC_29_97));
        assert_eq!(source.audio_rate, 48_000);
        project.settings.sample_rate = 44_100;
        assert!(PRESETS.iter().all(|preset| preset.settings(&project).audio_rate == 44_100));
        (project.settings.width, project.settings.height) = (3840, 2160);
        let full_hd = PRESETS[0].settings(&project);
        assert_eq!((full_hd.width, full_hd.height, full_hd.frame_rate), (1920, 1080, FrameRate::FPS_60));
        let bitrate = |preset: &Preset| match preset.settings(&project).rate {
            RateControl::Bitrate(bits) => bits,
            RateControl::Quality(_) => 0,
        };
        assert!(bitrate(&PRESETS[0]) > bitrate(&PRESETS[2]));
        assert_eq!(PRESETS[3].settings(&project).frame_rate, FrameRate::NTSC_29_97);
        for preset in PRESETS {
            let settings = preset.settings(&project);
            assert!(settings.width % 2 == 0 && settings.height % 2 == 0);
            assert!((1_000_000..=40_000_000).contains(&bitrate(&preset)));
        }
    }

    #[test]
    fn presets_keep_the_shape_of_the_project() {
        let mut project = Project::new("shapes");
        for ((width, height), full_hd, hd) in [
            ((1920, 1080), (1920, 1080), (1280, 720)),
            ((1080, 1920), (1080, 1920), (720, 1280)),
            ((2160, 2160), (1080, 1080), (720, 720)),
            ((1440, 1080), (1440, 1080), (960, 720)),
            ((3840, 1600), (1920, 800), (1280, 532)),
        ] {
            (project.settings.width, project.settings.height) = (width, height);
            let size = |preset: usize| {
                let settings = PRESETS[preset].settings(&project);
                (settings.width, settings.height)
            };
            assert_eq!((size(0), size(3), size(4)), (full_hd, hd, (width, height)));
        }
    }

    #[test]
    fn the_frame_count_covers_the_range() {
        let mut request = request("count.mp4");
        assert_eq!(request.frame_count(), 50);
        request.range = (secs(0.5), secs(0.51));
        assert_eq!(request.frame_count(), 1);
        request.range = (secs(1.0), secs(1.0));
        assert_eq!(request.frame_count(), 0);
    }

    #[test]
    fn a_project_is_rendered_to_a_playable_file() {
        let Some((device, queue)) = device() else { return };
        let request = request("full.mp4");
        let progress = Progress::default();

        let outcome = export(device, queue, &request, &progress);

        assert_eq!(outcome, Outcome::Finished);
        assert_eq!(progress.frames(), (50, 50));
        assert_eq!(progress.fraction(), 1.0);
        assert_eq!(progress.encoder(), Some(FALLBACK));
        let info = probe(&request.path).unwrap();
        assert!((info.duration.as_secs_f64() - 2.0).abs() < 0.1, "{:?}", info.duration);
        assert_eq!(
            info.video.map(|video| (video.width, video.height, video.frame_rate)),
            Some((320, 180, FrameRate::FPS_25))
        );

        // The picture follows the timeline: red, then blue.
        let mut reader = VideoReader::open(&request.path).unwrap();
        let early = reader.frame_at(10).unwrap().unwrap().rgba_at(160, 90);
        let late = reader.frame_at(40).unwrap().unwrap().rgba_at(160, 90);
        drop(reader);
        assert!(early[0] > 0.9 && early[2] < 0.1, "early {early:?}");
        assert!(late[2] > 0.9 && late[0] < 0.1, "late {late:?}");

        // The sound too: loud for a second and a half, then silent.
        let mut samples = Vec::new();
        vegars_media::decode::decode_audio(&request.path, |block| {
            samples.extend_from_slice(block);
            true
        })
        .unwrap();
        std::fs::remove_file(&request.path).ok();
        let level = |from: f64, to: f64| {
            let range = (from * 96_000.0) as usize..(to * 96_000.0) as usize;
            samples[range].iter().map(|sample| f32::from(*sample).abs() / 32_768.0).fold(0.0, f32::max)
        };
        assert!(level(0.3, 1.2) > 0.3, "tone level {}", level(0.3, 1.2));
        assert!(level(1.7, 1.95) < 0.02, "tail level {}", level(1.7, 1.95));
    }

    #[test]
    fn a_voice_on_one_side_is_exported_on_both() {
        let Some((device, queue)) = device() else { return };
        // The voice on the left, a hum on the right.
        let samples: Vec<i16> = (0..96_000)
            .flat_map(|n| {
                [if (n / 100) % 2 == 0 { 16_384 } else { -16_384 }, if (n / 400) % 2 == 0 { 3000 } else { -3000 }]
            })
            .collect();
        let levels = |name: &str, channels: Channels, muted: bool| {
            let mut request = request(name);
            let sound = request.project.tracks[1].events[0].id;
            let event = request.project.event_mut(sound).unwrap();
            (event.channels, event.muted) = (channels, muted);
            for store in request.audio.values_mut() {
                *store = Arc::new(PcmStore::from_samples(&samples));
            }
            assert_eq!(export(device.clone(), queue.clone(), &request, &Progress::default()), Outcome::Finished);
            let mut sound = Vec::new();
            vegars_media::decode::decode_audio(&request.path, |block| {
                sound.extend_from_slice(block);
                true
            })
            .unwrap();
            std::fs::remove_file(&request.path).unwrap();
            [0, 1].map(|side| {
                let heard = sound[48_000..96_000].iter().skip(side).step_by(2).map(|sample| f32::from(*sample).abs());
                heard.sum::<f32>() / 24_000.0 / 32_768.0
            })
        };
        let [left, right] = levels("both.mp4", Channels::Both, false);
        assert!(left > 0.35 && right < 0.15, "{left} {right}");
        let [left, right] = levels("left.mp4", Channels::Left, false);
        assert!(left > 0.35 && (left - right).abs() < 0.02, "{left} {right}");
        assert!(levels("muted.mp4", Channels::Both, true).iter().all(|level| *level < 0.001));
    }

    #[test]
    fn a_range_that_ends_within_a_picture_has_no_sound_of_what_follows() {
        let Some((device, queue)) = device() else { return };
        let mut request = request("tail.mp4");
        // 11 pictures at 25 per second are 13.2 at 30: 14 are written.
        request.settings.frame_rate = FrameRate::FPS_30;
        request.range.1 = Time::from_frames(11, FrameRate::FPS_25);
        let event = request.project.tracks[1].events[0].id;
        request.project.event_mut(event).unwrap().start = request.range.1;
        assert_eq!(export(device, queue, &request, &Progress::default()), Outcome::Finished);
        let mut loudest = 0;
        vegars_media::decode::decode_audio(&request.path, |block| {
            loudest = block.iter().fold(loudest, |loudest, sample| loudest.max(sample.unsigned_abs()));
            true
        })
        .unwrap();
        std::fs::remove_file(&request.path).unwrap();
        assert!(loudest < 100, "the next clip is heard: {loudest} of 32768");
    }

    #[test]
    fn an_export_is_brought_to_the_loudness_of_the_project() {
        let Some((device, queue)) = device() else { return };
        let mut request = request("loud.mp4");
        request.project.master.loudness = Some(-20.0);
        assert_eq!(export(device, queue, &request, &Progress::default()), Outcome::Finished);
        let mut meter = vegars_media::dsp::loudness::LoudnessMeter::default();
        vegars_media::decode::decode_audio(&request.path, |block| {
            meter.push(&block.iter().map(|sample| f32::from(*sample) / 32_768.0).collect::<Vec<_>>());
            true
        })
        .unwrap();
        std::fs::remove_file(&request.path).ok();
        let loudness = meter.integrated().unwrap();
        assert!((loudness + 20.0).abs() < 0.5, "{loudness} LUFS");
    }

    /// As FFmpeg opens the videos that are shown.
    #[cfg(windows)]
    #[test]
    fn a_file_in_use_is_refused_before_the_render() {
        use std::os::windows::fs::OpenOptionsExt;
        let Some((device, queue)) = device() else { return };
        let request = request("in-use.mp4");
        std::fs::write(&request.path, "the previous render").unwrap();
        let open = std::fs::OpenOptions::new().read(true).share_mode(3).open(&request.path).unwrap();
        let progress = Progress::default();
        let outcome = export(device.clone(), queue.clone(), &request, &progress);
        assert!(matches!(outcome, Outcome::Failed(error) if error.contains("est ouvert")));
        assert_eq!(progress.frames().0, 0);
        drop(open);
        assert_eq!(export(device, queue, &request, &progress), Outcome::Finished);
        std::fs::remove_file(&request.path).unwrap();
    }

    #[test]
    fn a_file_is_only_replaced_by_a_complete_render() {
        let Some((device, queue)) = device() else { return };
        let request = request("replaced.mp4");
        std::fs::write(&request.path, "the previous render").unwrap();
        let cancelled = Progress::default();
        cancelled.cancel();

        assert_eq!(export(device.clone(), queue.clone(), &request, &cancelled), Outcome::Cancelled);
        assert_eq!(std::fs::read(&request.path).unwrap(), b"the previous render");
        assert!(!unfinished_path(&request.path).exists());

        assert_eq!(export(device, queue, &request, &Progress::default()), Outcome::Finished);
        assert!(probe(&request.path).is_ok() && !unfinished_path(&request.path).exists());
        std::fs::remove_file(&request.path).unwrap();
    }

    #[test]
    fn a_render_that_stretches_sounds_can_be_cancelled() {
        let Some((device, queue)) = device() else { return };
        let mut request = request("stretching.mp4");
        let (track, media) = (request.project.tracks[1].id, request.project.tracks[1].events[0].media);
        for store in request.audio.values_mut() {
            *store = Arc::new(PcmStore::from_samples(&[1000; 96_000 * 25]));
        }
        // Many speeds of the same sound: more than ten seconds of work.
        for step in 0..1000 {
            let spec = EventSpec {
                name: "tone".into(),
                media,
                start: Time::from_secs(i64::from(step) + 2),
                length: secs(1.0),
                source_offset: Time::ZERO,
            };
            let id = request.project.add_event(track, spec).unwrap();
            request.project.event_mut(id).unwrap().rate = 1.1 + 0.001 * f64::from(step);
        }
        request.range.1 = secs(1002.0);
        let progress = Progress::default();
        progress.cancel();
        let start = Instant::now();
        assert_eq!(export(device, queue, &request, &progress), Outcome::Cancelled);
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    }

    #[test]
    fn a_complete_render_that_cannot_take_its_place_is_kept() {
        let Some((device, queue)) = device() else { return };
        let request = request("taken.mp4");
        // A folder of that name cannot be replaced.
        std::fs::create_dir_all(request.path.join("inside")).unwrap();
        let kept = unfinished_path(&request.path);

        let outcome = export(device, queue, &request, &Progress::default());

        let Outcome::Failed(reason) = outcome else { panic!("{outcome:?}") };
        assert!(reason.contains(&kept.display().to_string()), "{reason}");
        assert!(probe(&kept).is_ok());
        std::fs::remove_file(&kept).unwrap();
        std::fs::remove_dir_all(&request.path).unwrap();
    }

    #[test]
    fn a_media_that_goes_during_the_render_makes_it_fail() {
        let Some((device, queue)) = device() else { return };
        // The picture is itself a render.
        let picture = request("source.mp4");
        assert_eq!(export(device.clone(), queue.clone(), &picture, &Progress::default()), Outcome::Finished);
        let mut request = request("without.mp4");
        let video = probe(&picture.path).unwrap().video;
        let media = request.project.add_media(&picture.path, secs(2.0), video, None);
        let track = request.project.tracks[0].id;
        let spec = EventSpec {
            name: "source".into(),
            media: Some(media),
            start: secs(2.0),
            length: secs(1.0),
            source_offset: Time::ZERO,
        };
        request.project.add_event(track, spec).unwrap();
        request.range.1 = secs(3.0);

        let progress = Progress::default();
        let outcome = thread::scope(|scope| {
            let render = scope.spawn(|| export(device.clone(), queue.clone(), &request, &progress));
            while progress.frames().0 == 0 && !render.is_finished() {
                thread::yield_now();
            }
            std::fs::remove_file(&picture.path).unwrap();
            render.join().unwrap()
        });
        assert!(matches!(&outcome, Outcome::Failed(reason) if reason.contains("source.mp4")), "{outcome:?}");

        // Gone while the render was waiting for its turn: the same.
        let again = export(device.clone(), queue.clone(), &request, &Progress::default());
        assert!(matches!(&again, Outcome::Failed(reason) if reason.contains("source.mp4")), "{again:?}");

        // Missing when it was asked for: the user was told, and goes on without it.
        request.missing = vec![picture.path];
        assert_eq!(export(device, queue, &request, &Progress::default()), Outcome::Finished);
        std::fs::remove_file(&request.path).unwrap();
    }

    #[test]
    fn a_clip_in_the_shape_of_the_project_fills_a_smaller_render() {
        let Some((device, queue)) = device() else { return };
        let render = |request: &ExportRequest| {
            assert_eq!(export(device.clone(), queue.clone(), request, &Progress::default()), Outcome::Finished);
        };
        // An ultrawide screen, and a recording of it, which is itself a render.
        let mut recording = request("recording.mp4");
        (recording.project.settings.width, recording.project.settings.height) = (344, 144);
        recording.settings = PRESETS[4].settings(&recording.project);
        recording.range.1 = secs(0.2);
        render(&recording);
        let mut request = request("smaller.mp4");
        (request.project.settings.width, request.project.settings.height) = (3440, 1440);
        let video = probe(&recording.path).unwrap().video;
        let media = Some(request.project.add_media(&recording.path, secs(0.2), video, None));
        let track = request.project.tracks[0].id;
        let (start, length) = (secs(2.0), secs(0.2));
        let spec = EventSpec { name: "recording".into(), media, start, length, source_offset: Time::ZERO };
        request.project.add_event(track, spec).unwrap();
        request.settings = PRESETS[3].settings(&request.project);
        request.range = (start, start + Time::from_frames(1, request.settings.frame_rate));
        render(&request);

        // 1280 by 535.8 pixels, but an even number of them.
        let frame = VideoReader::open(&request.path).unwrap().frame_at(0).unwrap().unwrap();
        assert_eq!((frame.width, frame.height), (1280, 534));
        for x in [0, 1, 640, 1278, 1279] {
            assert!(frame.rgba_at(x, 267)[0] > 0.9, "column {x}: {:?}", frame.rgba_at(x, 267));
        }
        std::fs::remove_file(&recording.path).unwrap();
        std::fs::remove_file(&request.path).unwrap();
    }

    #[test]
    fn an_empty_range_or_an_unwritable_path_fails() {
        let Some((device, queue)) = device() else { return };
        let mut empty = request("empty.mp4");
        empty.range = (secs(1.0), secs(1.0));
        assert!(matches!(export(device.clone(), queue.clone(), &empty, &Progress::default()), Outcome::Failed(_)));

        let mut nowhere = request("nowhere.mp4");
        nowhere.path = PathBuf::from("Z:/vegars/no/such/folder/out.mp4");
        assert!(matches!(export(device, queue, &nowhere, &Progress::default()), Outcome::Failed(_)));
    }

    #[test]
    fn a_lut_that_goes_before_the_render_makes_it_fail_if_it_is_needed() {
        let Some((device, queue)) = device() else { return };
        let mut request = request("lut.mp4");
        request.range.1 = secs(0.1);
        let render = |request: &ExportRequest| export(device.clone(), queue.clone(), request, &Progress::default());
        let lut = request.project.add_lut("Z:/luts/chaud.cube".into());
        assert_eq!(render(&request), Outcome::Finished, "nothing uses it");
        let shown = request.project.tracks[0].events[0].id;
        request.project.event_mut(shown).unwrap().fx.lut = Some(vegars_core::LutUse { id: lut, amount: 1.0 });
        let outcome = render(&request);
        assert!(matches!(&outcome, Outcome::Failed(reason) if reason.contains("chaud.cube")), "{outcome:?}");
        let range = std::mem::replace(&mut request.range, (secs(1.0), secs(1.1)));
        assert_eq!(render(&request), Outcome::Finished, "only used by another region");
        request.range = range;
        let track = request.project.tracks[0].id;
        request.project.track_mut(track).unwrap().mute = true;
        assert_eq!(render(&request), Outcome::Finished, "only used on a muted track");
        request.project.track_mut(track).unwrap().mute = false;
        request.missing = vec!["Z:/luts/chaud.cube".into()];
        assert_eq!(render(&request), Outcome::Finished);
        std::fs::remove_file(&request.path).unwrap();
    }

    #[test]
    fn a_job_reports_progress_and_wakes_its_owner_when_done() {
        let Some((device, queue)) = device() else { return };
        let woken = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&woken);
        let job = ExportJob::start(device, queue, request("job.mp4"), move || flag.store(true, Ordering::Relaxed));
        assert_eq!(job.progress().frames().1, 50);

        let deadline = Instant::now() + Duration::from_secs(60);
        while job.outcome().is_none() {
            assert!(Instant::now() < deadline, "the export never finished");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(job.outcome(), Some(Outcome::Finished));
        assert!(woken.load(Ordering::Relaxed));
        assert!(job.path.exists());
        std::fs::remove_file(&job.path).ok();
    }

    #[test]
    fn an_encoder_that_fails_is_told_and_stops_the_rest() {
        let request = request("refused.mp4");
        let encoder = Mp4Encoder::create(&request.path, &request.settings).unwrap();
        let (steps, received) = sync_channel(STEPS_AHEAD);
        let (used, _free) = channel();
        let progress = Progress::default();
        let size = (request.settings.width, request.settings.height);
        thread::scope(|scope| {
            // It takes the queue along when it ends.
            let encoding = scope.spawn(|| {
                let received = received;
                encode(encoder, size, &received, &used, &progress)
            });
            // A picture with nothing in it, until nobody listens.
            while steps.send(Step::default()).is_ok() {}
            assert!(matches!(encoding.join().unwrap(), Err(MediaError::Encoder(_))));
        });
        assert_eq!(progress.frames().0, 0);
        std::fs::remove_file(&request.path).unwrap();
    }
}
