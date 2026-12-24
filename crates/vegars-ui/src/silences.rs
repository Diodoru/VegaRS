//! "Supprimer les silences" window: finds the pauses of an audio track, shows
//! them on the timeline and cuts them out, picture included.

use egui::{ComboBox, Grid, RichText, Slider, Ui};
use vegars_core::{ops, Channels, Event, RippleScope, Time, Track, TrackId, TrackKind};
use vegars_media::{peaks::BASE_FRAMES_PER_PEAK, PCM_RATE};

use crate::editor::Editor;
use crate::panels::parse_number;
use crate::theme;

/// What counts as a silence.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings {
    /// Loudest peak of a silence, in dB.
    threshold: f32,
    /// Shortest silence, in seconds.
    shortest: f64,
    /// What is kept on the side of a sound, in seconds: words have quiet ends.
    margin: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self { threshold: -40.0, shortest: 0.5, margin: 0.15 }
    }
}

/// A stretch of the timeline.
type Range = (Time, Time);
/// The first and last frames of a part of a sound.
type Frames = (u64, u64);

/// The silences of `event`, on the timeline and in order, without their margins. `None`
/// when its sound is not known.
fn silences_of(editor: &Editor, event: &Event, settings: &Settings) -> Option<Vec<Range>> {
    let media = editor.project.media(event.media?)?;
    let asset = editor.library.get(&media.path)?;
    let audio = asset.audio_stream(event.audio_stream).filter(|audio| audio.pcm.is_complete())?;
    let peaks = audio.peaks.read().unwrap_or_else(|poisoned| poisoned.into_inner());

    let rate = f64::from(PCM_RATE);
    let frames = |time: Time| (time.as_secs_f64() * rate).round().max(0.0) as u64;
    let (from, to) = (frames(event.source_offset), frames(event.source_offset + event.source_span()));
    // What could not be read of a file is not a silence.
    if to > audio.pcm.frames() && editor.library.is_incomplete(&media.path) {
        return None;
    }
    // Peaks round a silence down by up to one of them at each end.
    let shortest = ((settings.shortest * event.rate * rate) as u64).saturating_sub(2 * BASE_FRAMES_PER_PEAK as u64);
    let level = 10_f32.powf(settings.threshold / 20.0);
    let margin = Time::from_secs_f64(settings.margin);
    let on_timeline = |frame: u64| {
        // An event can start before its media does.
        let elapsed = Time::from_secs_f64((frame as f64 / rate - event.source_offset.as_secs_f64()) / event.rate);
        if event.reversed {
            event.end() - elapsed
        } else {
            event.start + elapsed
        }
    };
    let silence = |(first, last): Frames| {
        let (mut start, mut end) = (on_timeline(first), on_timeline(last));
        let (mut open_start, mut open_end) = (first == from, last == to);
        if event.reversed {
            (start, end) = (end, start);
            (open_start, open_end) = (open_end, open_start);
        }
        // The edges of the event are not sounds: nothing to spare there. The
        // cuts fall between two pictures, as do those made by hand.
        let start = if open_start { event.start } else { editor.quantize(start + margin) };
        let end = if open_end { event.end() } else { editor.quantize(end - margin) };
        (start.max(event.start), end.min(event.end()))
    };
    let found = peaks.silences(from, to, level, shortest).into_iter().map(silence);
    let mut found: Vec<Range> = found.filter(|(start, end)| start < end).collect();
    // Those of a reversed event come last first.
    found.sort();
    Some(found)
}

/// What is left of sorted `ranges` outside sorted `holes`.
fn subtract(ranges: &[Range], holes: &[Range]) -> Vec<Range> {
    let mut left = Vec::with_capacity(ranges.len());
    let mut holes = holes.iter().peekable();
    for &(mut start, end) in ranges {
        while holes.next_if(|hole| hole.1 <= start).is_some() {}
        let mut ahead = holes.clone();
        while let Some(hole) = ahead.next_if(|hole| hole.0 < end) {
            if hole.0 > start {
                left.push((start, hole.0));
            }
            start = start.max(hole.1);
        }
        if start < end {
            left.push((start, end));
        }
    }
    left
}

/// The silences of a track. `None` while the sound of one of its events is
/// still being read, or cannot be.
fn silences(editor: &Editor, track: &Track, settings: &Settings) -> Option<Vec<Range>> {
    let mut quiet = Vec::new();
    let mut loud = Vec::new();
    // Muted events are left alone: neither a sound nor a silence to cut.
    for event in track.events.iter().filter(|event| !event.muted) {
        let found = silences_of(editor, event, settings)?;
        loud.extend(subtract(&[(event.start, event.end())], &found));
        quiet.extend(found);
    }
    // Where events overlap, all of them have to be silent.
    let (quiet, loud) = (ops::merge_spans(quiet), ops::merge_spans(loud));
    let shortest = Time::from_frames(2, editor.project.settings.frame_rate);
    let mut silences = subtract(&quiet, &loud);
    silences.retain(|(start, end)| *end - *start >= shortest);
    Some(silences)
}

#[derive(Default)]
pub struct SilencesDialog {
    open: bool,
    track: Option<TrackId>,
    settings: Settings,
    scope: RippleScope,
}

/// The audio track the user most likely means: that of the selected event,
/// else the first one with something on it.
fn likely_track(editor: &Editor) -> Option<TrackId> {
    let selected = editor.selected_of_kind(TrackKind::Audio).first().and_then(|id| editor.project.find_event(*id));
    let used = || editor.project.tracks.iter().find(|track| track.kind == TrackKind::Audio && !track.events.is_empty());
    selected.map(|(track, _)| track.id).or_else(|| used().map(|track| track.id))
}

impl SilencesDialog {
    pub fn show_window(&mut self, editor: &Editor) {
        (self.open, self.track, self.scope) = (true, likely_track(editor), editor.project.ripple_scope);
    }

    /// Show the window if it is open; call once per frame.
    pub fn ui(&mut self, ctx: &egui::Context, editor: &mut Editor) {
        if !self.open {
            return;
        }
        let track = self.track.and_then(|id| editor.project.track(id));
        let found = track.map(|track| silences(editor, track, &self.settings));
        let mut open = true;
        let mut done = false;
        egui::Window::new("Supprimer les silences")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_pos([24.0, 90.0])
            .show(ctx, |ui| done = self.contents(ui, editor, found.as_ref()));
        self.open = open && !done && !ctx.input(|input| input.key_pressed(egui::Key::Escape));
        editor.silences = found.flatten().filter(|_| self.open).unwrap_or_default();
    }

    /// Returns whether the user is done.
    fn contents(&mut self, ui: &mut Ui, editor: &mut Editor, found: Option<&Option<Vec<Range>>>) -> bool {
        Grid::new("silences").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Piste à analyser");
            let name = self.track.and_then(|id| editor.project.track(id)).map_or("aucune", |track| track.name.as_str());
            ComboBox::from_id_salt("silences_track").width(190.0).selected_text(name).show_ui(ui, |ui| {
                for track in editor.project.tracks.iter().filter(|track| track.kind == TrackKind::Audio) {
                    ui.selectable_value(&mut self.track, Some(track.id), &track.name);
                }
            });
            ui.end_row();

            ui.label("Silence en dessous de");
            ui.add(Slider::new(&mut self.settings.threshold, -70.0..=-10.0).suffix(" dB").max_decimals(0));
            ui.end_row();
            ui.label("Pendant au moins");
            ui.add(
                Slider::new(&mut self.settings.shortest, 0.1..=5.0)
                    .suffix(" s")
                    .max_decimals(2)
                    .custom_parser(parse_number)
                    .logarithmic(true),
            );
            ui.end_row();
            ui.label("Marge gardée");
            ui.add(
                Slider::new(&mut self.settings.margin, 0.0..=1.0)
                    .suffix(" s")
                    .max_decimals(2)
                    .custom_parser(parse_number),
            )
            .on_hover_text("Ce qui reste du silence avant et après chaque son");
            ui.end_row();

            ui.label("Refermer les trous sur");
            ui.vertical(|ui| {
                ui.radio_value(&mut self.scope, RippleScope::AffectedTracks, "les pistes coupées");
                ui.radio_value(&mut self.scope, RippleScope::AllTracks, "toutes les pistes, marqueurs et régions");
            });
            ui.end_row();
        });
        ui.add_space(4.0);
        ui.label(RichText::new("L'image et les sons groupés avec cette piste sont coupés avec elle.").small());
        let one_sided = |event: &Event| !event.muted && event.channels != Channels::Both;
        if self.track.and_then(|id| editor.project.track(id)).is_some_and(|track| track.events.iter().any(one_sided)) {
            let note =
                "Des clips ne jouent qu'un canal : les deux sont analysés, un bruit sur l'autre cache des silences.";
            ui.label(RichText::new(note).color(theme::METER_MID).small());
        }
        ui.separator();

        let none = Vec::new();
        let ranges = match found {
            None => {
                ui.colored_label(theme::TEXT_DIM, "Aucune piste audio à analyser.");
                &none
            }
            Some(None) => {
                ui.colored_label(theme::METER_MID, "Le son de cette piste n'est pas disponible, ou encore en lecture.");
                &none
            }
            Some(Some(ranges)) if ranges.is_empty() => {
                ui.colored_label(theme::TEXT_DIM, "Aucun silence avec ces réglages.");
                ranges
            }
            Some(Some(ranges)) => {
                ui.label(format!("{} : {}", count_text(ranges), length_text(ranges)));
                ranges
            }
        };
        let mut done = false;
        ui.horizontal(|ui| {
            let remove = egui::Button::new(RichText::new("Supprimer").strong());
            if ui.add_enabled(!ranges.is_empty(), remove).clicked() {
                done = remove_silences(editor, self.track, ranges, self.scope);
            }
            done |= ui.button("Fermer").clicked();
        });
        done
    }
}

fn count_text(ranges: &[Range]) -> String {
    match ranges.len() {
        1 => "1 silence".to_owned(),
        count => format!("{count} silences"),
    }
}

/// How long the silences are, all together.
fn length_text(ranges: &[Range]) -> String {
    let seconds: f64 = ranges.iter().map(|(start, end)| (*end - *start).as_secs_f64()).sum();
    let text = if seconds < 60.0 {
        format!("{seconds:.1} s")
    } else {
        format!("{} min {:02} s", seconds as u64 / 60, seconds as u64 % 60)
    };
    text.replace('.', ",")
}

/// Cut the silences out as one undo step.
fn remove_silences(editor: &mut Editor, track: Option<TrackId>, ranges: &[Range], scope: RippleScope) -> bool {
    let Some(track) = track else { return false };
    let cut = ranges.to_vec();
    let done = editor.apply_with("Supprimer les silences", move |project| ops::cut_ranges(project, track, &cut, scope));
    if done {
        editor.status = format!("{} en moins ({})", count_text(ranges), length_text(ranges));
    }
    done
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    /// A mono WAV file: `(seconds, loud)` one after the other.
    fn wav(path: &std::path::Path, parts: &[(f64, bool)]) {
        let rate = 48_000;
        let mut samples: Vec<i16> = Vec::new();
        for (seconds, loud) in parts {
            let count = (seconds * f64::from(rate)) as usize;
            samples.extend((0..count).map(|n| if *loud { ((n as f64 * 0.06).sin() * 12_000.0) as i16 } else { 0 }));
        }
        let size = samples.len() as u32 * 2;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((36 + size).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16_u32.to_le_bytes());
        bytes.extend([1_u16, 1].iter().flat_map(|value| value.to_le_bytes()));
        bytes.extend([rate as u32, rate as u32 * 2].iter().flat_map(|value: &u32| value.to_le_bytes()));
        bytes.extend([2_u16, 16].iter().flat_map(|value| value.to_le_bytes()));
        bytes.extend(b"data");
        bytes.extend(size.to_le_bytes());
        bytes.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
        std::fs::write(path, bytes).unwrap();
    }

    /// An editor with a sound on its audio track: 1 s of silence, 2 s of
    /// sound, 2 s of silence, 1 s of sound, 0.3 s of silence, 1 s of sound.
    fn editor_with_voice(name: &str) -> (Editor, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("vegars-{name}-{}.wav", std::process::id()));
        wav(&path, &[(1.0, false), (2.0, true), (2.0, false), (1.0, true), (0.3, false), (1.0, true)]);
        let mut editor = Editor::default();
        place(&mut editor, &path);
        (editor, path)
    }

    /// Put the sound at `path` ten seconds into the timeline, once it is read.
    fn place(editor: &mut Editor, path: &std::path::Path) {
        editor.import_media(path.to_owned(), Some(crate::import::Placement { at: secs(10.0), track_index: None }));
        let deadline = Instant::now() + Duration::from_secs(20);
        while editor.project.all_events().count() == 0 || editor.library.is_busy() {
            assert!(Instant::now() < deadline, "{}", editor.status);
            editor.poll_media();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn found(editor: &Editor, settings: &Settings) -> Vec<(f64, f64)> {
        let track = editor.project.tracks.iter().find(|track| track.kind == TrackKind::Audio).unwrap();
        let ranges = silences(editor, track, settings).unwrap();
        let round = |time: Time| (time.as_secs_f64() * 100.0).round() / 100.0;
        ranges.into_iter().map(|(start, end)| (round(start), round(end))).collect()
    }

    #[test]
    fn silences_are_found_where_they_are_on_the_timeline() {
        let (mut editor, path) = editor_with_voice("silences");
        let settings = Settings { margin: 0.2, ..Settings::default() };
        // The margin is kept beside the sounds, not at the start of the event.
        assert_eq!(found(&editor, &settings), [(10.0, 10.8), (13.2, 14.8)]);
        assert_eq!(found(&editor, &Settings { shortest: 0.2, margin: 0.0, ..settings }).len(), 3);
        assert!(found(&editor, &Settings { shortest: 3.0, ..settings }).is_empty());

        // Backwards, then twice as fast: 1 s, 0.3 s, 1 s, 2 s, 2 s, 1 s.
        let id = editor.project.all_events().next().unwrap().id;
        editor.project.event_mut(id).unwrap().reversed = true;
        assert_eq!(found(&editor, &settings), [(12.52, 14.08), (16.52, 17.3)]);
        let event = editor.project.event_mut(id).unwrap();
        (event.reversed, event.rate, event.length) = (false, 2.0, event.length.scale(0.5));
        assert_eq!(found(&editor, &settings), [(10.0, 10.28), (11.72, 12.28)]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn an_event_that_starts_before_its_media_has_its_silences_in_place() {
        let (mut editor, path) = editor_with_voice("early");
        std::fs::remove_file(path).unwrap();
        let settings = Settings { margin: 0.0, ..Settings::default() };
        // The left edge is dragged two seconds before the start of the media:
        // the sounds stay from 11 to 13 s, and from 15 s on.
        let id = editor.project.tracks[1].events[0].id;
        editor.apply(vegars_core::Edit::TrimStart { id, new_start: secs(8.0) });
        assert_eq!(found(&editor, &settings), [(8.0, 11.0), (13.0, 15.0)]);
        editor.project.event_mut(id).unwrap().reversed = true;
        assert_eq!(found(&editor, &settings), [(10.32, 12.28), (14.32, 17.3)]);
    }

    #[test]
    fn overlapping_events_must_all_be_silent() {
        let range = |a: i64, b: i64| (Time::from_secs(a), Time::from_secs(b));
        let holes = [range(0, 1), range(3, 4), range(6, 12)];
        assert_eq!(
            subtract(&[range(0, 5), range(5, 8), range(10, 14)], &holes),
            [range(1, 3), range(4, 5), range(5, 6), range(12, 14)]
        );
        assert_eq!(subtract(&[range(0, 5)], &[]), [range(0, 5)]);

        let (mut editor, path) = editor_with_voice("overlap");
        let settings = Settings { margin: 0.0, ..Settings::default() };
        // The same sound again, two seconds later: it speaks from 13 to 15 s,
        // during the pause of the first one, and is silent from 15 to 17 s,
        // when the first one speaks.
        let track = editor.project.tracks[1].id;
        let first = editor.project.tracks[1].events[0].clone();
        editor
            .project
            .add_event(
                track,
                vegars_core::EventSpec {
                    name: "bis".into(),
                    media: first.media,
                    start: secs(12.0),
                    length: first.length,
                    source_offset: Time::ZERO,
                },
            )
            .unwrap();
        assert_eq!(found(&editor, &settings), [(10.0, 11.0)]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn silences_are_removed_in_one_step() {
        let (mut editor, path) = editor_with_voice("remove");
        let track = editor.project.tracks[1].id;
        let before = editor.project.clone();
        let ranges = silences(&editor, &editor.project.tracks[1], &Settings::default()).unwrap();
        assert!(remove_silences(&mut editor, Some(track), &ranges, RippleScope::AffectedTracks));
        assert_eq!(editor.project.tracks[1].events.len(), 2);
        assert!(editor.status.starts_with("2 silences en moins (2,"), "{}", editor.status);
        editor.undo();
        assert_eq!(editor.project, before);
        // A sound that cannot be read is not taken for a silence.
        assert!(silences(&Editor::with_project(before.clone()), &before.tracks[1], &Settings::default()).is_none());
        std::fs::remove_file(path).unwrap();
    }

    /// Windows refuses to read a locked file, as it does one on a lost drive.
    #[cfg(windows)]
    #[test]
    fn what_could_not_be_read_is_not_a_silence() {
        use std::sync::{Arc, Mutex};
        let path = std::env::temp_dir().join(format!("vegars-unread-{}.wav", std::process::id()));
        wav(&path, &[(30.0, true)]);
        let mut editor = Editor::default();
        // Locked by the thread that reads it, once it has started.
        let lock = Arc::new(Mutex::new((0, None)));
        let (held, locked) = (Arc::clone(&lock), path.clone());
        editor.library.set_waker(move || {
            let (woken, file) = &mut *held.lock().unwrap();
            *woken += 1;
            if *woken == 2 {
                let opened = std::fs::File::open(&locked).unwrap();
                opened.lock().unwrap();
                *file = Some(opened);
            }
        });
        place(&mut editor, &path);
        lock.lock().unwrap().1.take();
        std::fs::remove_file(&path).unwrap();
        assert!(editor.library.is_incomplete(&path));
        let track = &editor.project.tracks[1];
        assert_eq!(silences(&editor, track, &Settings::default()), None);
        // What was read can be told.
        let mut read = track.clone();
        Arc::make_mut(&mut read).events[0].length = secs(0.1);
        assert_eq!(silences(&editor, &read, &Settings::default()), Some(Vec::new()));
    }

    #[test]
    fn a_muted_event_is_neither_a_sound_nor_a_silence() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let index = editor.project.tracks.iter().position(|track| track.kind == TrackKind::Audio).unwrap();
        let settings = Settings::default();
        // Their sound is not known: nothing can be said of the track.
        assert_eq!(silences(&editor, &editor.project.tracks[index], &settings), None);
        std::sync::Arc::make_mut(&mut editor.project.tracks[index])
            .events
            .iter_mut()
            .for_each(|event| event.muted = true);
        assert_eq!(silences(&editor, &editor.project.tracks[index], &settings), Some(Vec::new()));
    }
}
