//! "Effets audio" window: the gate, the equaliser, the compressor and the
//! ducking of an audio track.

use egui::{RichText, Ui};
use vegars_core::{AudioFx, Edit, EqBand, TrackId, TrackKind};

use crate::editor::Editor;
use crate::panels::edit_slider;
use crate::theme;

/// Kind of gesture, for merging the edits of a drag into one undo step.
const GESTURE: u64 = 0x4146_5800_0000_0000;

/// Names of the bands of the equaliser, and the frequencies each covers.
const BANDS: [(&str, std::ops::RangeInclusive<f32>); 4] = [
    ("Graves", 20.0..=500.0),
    ("Bas-médiums", 80.0..=2000.0),
    ("Hauts-médiums", 500.0..=10_000.0),
    ("Aigus", 2000.0..=20_000.0),
];

/// A row of the settings being drawn.
struct Row<'a> {
    ui: &'a mut Ui,
    /// The user let go of a slider: the gesture is over.
    ended: bool,
}

impl Row<'_> {
    fn slider(
        &mut self,
        name: &str,
        value: &mut f32,
        decimals: i32,
        slider: impl FnOnce(egui::Slider<'_>) -> egui::Slider<'_>,
        range: std::ops::RangeInclusive<f32>,
    ) {
        self.ui.label(name);
        let response = self.ui.add(slider(edit_slider(value, range, decimals)));
        self.ended |= response.drag_stopped() || response.lost_focus();
        self.ui.end_row();
    }

    fn decibels(&mut self, name: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>) {
        self.slider(name, value, 1, |slider| slider.suffix(" dB").fixed_decimals(1), range);
    }

    fn time(&mut self, name: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>) {
        self.slider(name, value, 0, |slider| slider.suffix(" ms").logarithmic(true).fixed_decimals(0), range);
    }
}

/// An effect: its switch, then its settings while it is on. Returns whether a
/// gesture ended.
fn section(ui: &mut Ui, title: &str, hint: &str, enabled: &mut bool, settings: impl FnOnce(&mut Row<'_>)) -> bool {
    ui.checkbox(enabled, RichText::new(title).strong()).on_hover_text(hint);
    let mut ended = false;
    if *enabled {
        egui::Grid::new(title).num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
            let mut row = Row { ui, ended: false };
            settings(&mut row);
            ended = row.ended;
        });
    }
    ui.separator();
    ended
}

/// Draw the settings of `fx`. `others` are the tracks that can duck this one.
/// Returns whether a gesture ended.
fn contents(ui: &mut Ui, fx: &mut AudioFx, others: &[(TrackId, String)]) -> bool {
    let AudioFx { gate, eq, compressor, ducking } = fx;
    let mut ended =
        section(ui, "Noise Gate", "Coupe la piste quand il ne reste que le bruit de fond", &mut gate.enabled, |row| {
            row.decibels("Seuil", &mut gate.threshold_db, -80.0..=0.0);
            row.time("Fermeture", &mut gate.release_ms, 10.0..=2000.0);
        });
    ended |= section(
        ui,
        "Égaliseur",
        "Quatre bandes : deux en plateau aux extrémités, deux en cloche au milieu",
        &mut eq.enabled,
        |row| {
            for ((name, frequencies), band) in BANDS.into_iter().zip(&mut eq.bands) {
                let EqBand { frequency, gain_db, .. } = band;
                row.ui.label(name);
                row.ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = 90.0;
                    let gain = ui.add(edit_slider(gain_db, -18.0..=18.0, 1).suffix(" dB").fixed_decimals(1));
                    let place = edit_slider(frequency, frequencies, 0).logarithmic(true);
                    let place = ui.add(place.suffix(" Hz").fixed_decimals(0));
                    row.ended |= [gain, place].iter().any(|response| response.drag_stopped() || response.lost_focus());
                });
                row.ui.end_row();
            }
        },
    );
    ended |= section(
        ui,
        "Compresseur",
        "Réduit l'écart entre les passages forts et faibles",
        &mut compressor.enabled,
        |row| {
            row.decibels("Seuil", &mut compressor.threshold_db, -60.0..=0.0);
            row.slider("Taux", &mut compressor.ratio, 1, |slider| slider.suffix(" : 1").fixed_decimals(1), 1.0..=20.0);
            row.time("Attaque", &mut compressor.attack_ms, 0.1..=200.0);
            row.time("Relâchement", &mut compressor.release_ms, 10.0..=2000.0);
            row.decibels("Gain de sortie", &mut compressor.makeup_db, 0.0..=24.0);
        },
    );
    ended |= section(
        ui,
        "Ducking",
        "Baisse cette piste (une musique) dès qu'une autre (une voix) se fait entendre",
        &mut ducking.enabled,
        |row| {
            row.ui.label("Piste écoutée");
            let name = others.iter().find(|(id, _)| Some(*id) == ducking.source).map(|(_, name)| name.as_str());
            egui::ComboBox::from_id_salt("ducking_source").selected_text(name.unwrap_or("Choisir...")).show_ui(
                row.ui,
                |ui| {
                    for (id, name) in others {
                        ui.selectable_value(&mut ducking.source, Some(*id), name);
                    }
                },
            );
            row.ui.end_row();
            row.decibels("Seuil", &mut ducking.threshold_db, -80.0..=0.0);
            row.decibels("Réduction", &mut ducking.amount_db, 0.0..=40.0);
            row.time("Attaque", &mut ducking.attack_ms, 5.0..=1000.0);
            row.time("Relâchement", &mut ducking.release_ms, 50.0..=5000.0);
        },
    );
    ended
}

/// The window for the track in `shown`, until it is closed or the track goes.
pub fn window(ctx: &egui::Context, editor: &mut Editor, shown: &mut Option<TrackId>) {
    let Some(track) = shown.and_then(|id| editor.project.track(id)) else {
        *shown = None;
        return;
    };
    let (id, before) = (track.id, track.audio_fx);
    let title = format!("Effets audio : {}", track.name);
    let others: Vec<(TrackId, String)> = editor
        .project
        .tracks
        .iter()
        .filter(|other| other.kind == TrackKind::Audio && other.id != id)
        .map(|other| (other.id, other.name.clone()))
        .collect();
    let (mut fx, mut open, mut ended) = (before, true, false);
    egui::Window::new(title)
        .id(egui::Id::unique("track_audio_fx"))
        .default_pos([230.0, 90.0])
        .open(&mut open)
        .resizable(false)
        .show(ctx, |ui| {
            ui.set_min_width(330.0);
            ended = contents(ui, &mut fx, &others);
            ui.label(
                RichText::new("Dans l'ordre : gate, égaliseur, compresseur, ducking.").color(theme::TEXT_DIM).small(),
            );
        });
    if fx != before {
        let edit = Edit::SetTrackAudioFx { track: id, fx };
        let switches = |fx: &AudioFx| {
            (fx.gate.enabled, fx.eq.enabled, fx.compressor.enabled, fx.ducking.enabled, fx.ducking.source)
        };
        if switches(&fx) == switches(&before) {
            editor.apply_live(edit, GESTURE ^ id.0);
        } else {
            editor.apply(edit);
        }
    }
    // A press that takes the keyboard away from a number has begun something else.
    if ended && !ctx.input(|input| input.pointer.any_down()) {
        editor.end_live();
    }
    if !open {
        *shown = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_follows_its_track() {
        let mut editor = Editor::default();
        let track = editor.project.tracks.iter().find(|track| track.kind == TrackKind::Audio).unwrap().id;
        editor.project.track_mut(track).unwrap().audio_fx.compressor.enabled = true;
        let ctx = egui::Context::default();
        let mut shown = Some(track);
        let frame = |editor: &mut Editor, shown: &mut Option<TrackId>| {
            let output = ctx.run_ui(egui::RawInput::default(), |ui| window(ui.ctx(), editor, shown));
            output.drop_without_applying_deltas();
        };
        frame(&mut editor, &mut shown);
        assert_eq!(shown, Some(track));
        assert_eq!(editor.undo_label(), None, "drawing changes nothing");

        editor.project.remove_track(track).unwrap();
        frame(&mut editor, &mut shown);
        assert_eq!(shown, None);
    }
}
