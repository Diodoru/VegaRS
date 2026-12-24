//! Stereo master bus meter with peak hold.

use std::time::Instant;

use egui::{pos2, Align2, FontId, Rect, Response, Stroke, Ui};

use vegars_core::{Edit, MasterBus, MasterLimiter};

use crate::editor::Editor;
use crate::panels::parse_number;
use crate::theme;

/// Bottom of the meter scale, in decibels.
const FLOOR_DB: f32 = -60.0;
/// Fall speed of the bars, in decibels per second.
const RELEASE_DB_PER_SECOND: f32 = 36.0;
/// How long a peak marker stays before falling, in seconds.
const HOLD_SECONDS: f32 = 1.2;

pub fn to_db(level: f32) -> f32 {
    if level <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * level.log10()
    }
}

/// Height fraction (0..=1) of a decibel value on the meter scale.
pub fn db_to_fraction(db: f32) -> f32 {
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

/// Meter ballistics for one channel: instant attack, linear release in dB,
/// and a held peak marker.
#[derive(Clone, Copy, Debug)]
pub struct Channel {
    /// Displayed level in dB.
    pub level_db: f32,
    pub peak_db: f32,
    peak_age: f32,
}

impl Default for Channel {
    fn default() -> Self {
        Self { level_db: FLOOR_DB, peak_db: FLOOR_DB, peak_age: 0.0 }
    }
}

impl Channel {
    pub fn update(&mut self, level: f32, dt: f32) {
        let input = to_db(level).max(FLOOR_DB);
        self.level_db = input.max(self.level_db - RELEASE_DB_PER_SECOND * dt);
        self.peak_age += dt;
        if self.level_db >= self.peak_db {
            self.peak_db = self.level_db;
            self.peak_age = 0.0;
        } else if self.peak_age > HOLD_SECONDS {
            self.peak_db = (self.peak_db - RELEASE_DB_PER_SECOND * dt).max(self.level_db);
        }
    }

    fn is_idle(&self) -> bool {
        self.level_db <= FLOOR_DB && self.peak_db <= FLOOR_DB
    }
}

#[derive(Default)]
pub struct MeterState {
    channels: [Channel; 2],
    last_update: Option<Instant>,
}

/// Kind of gesture, for merging the edits of a drag into one undo step.
const GESTURE: u64 = 0x4D41_5354_4552_0000;

/// Settings of the master bus: its limiter, and the loudness of exports.
fn master_settings(ui: &mut Ui, editor: &mut Editor) {
    let before = editor.project.master;
    let mut master = before;
    // A press that takes the keyboard away from a number has begun something else.
    let ended = |response: &Response| {
        (response.drag_stopped() || response.lost_focus()) && !response.ctx.input(|input| input.pointer.any_down())
    };
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut master.limiter.enabled, "Limiteur")
            .on_hover_text("Empêche le mixage de saturer, sans le déformer (lecture et rendu)");
        let (low, high) = MasterLimiter::CEILINGS;
        let ceiling = egui::DragValue::new(&mut master.limiter.ceiling_db)
            .range(low..=high)
            .speed(0.05)
            .fixed_decimals(1)
            .custom_parser(parse_number)
            .suffix(" dB");
        let response = ui.add_enabled(master.limiter.enabled, ceiling).on_hover_text("Plafond (crête réelle)");
        if ended(&response) {
            editor.end_live();
        }
    });
    ui.horizontal_wrapped(|ui| {
        let mut normalise = master.loudness.is_some();
        ui.checkbox(&mut normalise, "Rendu à").on_hover_text(
            "Amène le fichier rendu à ce volume sonore, sans dépasser -1 dB en crête réelle.\n\
             -14 LUFS : YouTube, Spotify. -23 LUFS : télévision européenne.",
        );
        let mut target = master.loudness.unwrap_or(MasterBus::STREAMING_LOUDNESS);
        let (low, high) = MasterBus::LOUDNESSES;
        let value = egui::DragValue::new(&mut target)
            .range(low..=high)
            .speed(0.05)
            .fixed_decimals(1)
            .custom_parser(parse_number)
            .suffix(" LUFS");
        let response = ui.add_enabled(normalise, value);
        if ended(&response) {
            editor.end_live();
        }
        master.loudness = normalise.then_some(target);
    });
    let toggled = |a: &MasterBus, b: &MasterBus| {
        a.limiter.enabled != b.limiter.enabled || a.loudness.is_some() != b.loudness.is_some()
    };
    if toggled(&master, &before) {
        editor.apply(Edit::SetMaster { master });
    } else if master != before {
        editor.apply_live(Edit::SetMaster { master }, GESTURE);
    }
}

pub fn show(ui: &mut Ui, state: &mut MeterState, editor: &mut Editor, now: Instant) {
    master_settings(ui, editor);
    let dt = state.last_update.map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32()).min(0.25);
    state.last_update = Some(now);
    let levels = editor.master_levels(now);
    for (channel, level) in state.channels.iter_mut().zip(levels) {
        channel.update(level, dt);
    }
    if !state.channels.iter().all(Channel::is_idle) {
        ui.ctx().request_repaint();
    }

    let rect = ui.available_rect_before_wrap();
    ui.allocate_rect(rect, egui::Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    let font = FontId::monospace(9.0);
    let bars =
        Rect::from_min_max(pos2(rect.left() + 8.0, rect.top() + 24.0), pos2(rect.right() - 30.0, rect.bottom() - 20.0));
    if !bars.is_positive() {
        return;
    }
    let y_of = |db: f32| bars.bottom() - bars.height() * db_to_fraction(db);

    let peak = state.channels.iter().map(|c| c.peak_db).fold(FLOOR_DB, f32::max);
    let readout = if peak <= FLOOR_DB { "-inf".to_owned() } else { format!("{peak:+.1}") };
    painter.text(
        pos2(bars.center().x, rect.top() + 6.0),
        Align2::CENTER_TOP,
        readout,
        FontId::monospace(11.0),
        theme::TEXT,
    );

    for db in [0.0, -6.0, -12.0, -24.0, -36.0, -48.0] {
        let y = y_of(db);
        painter.hline(bars.right() + 2.0..=bars.right() + 6.0, y, Stroke::new(1.0, theme::BORDER));
        painter.text(
            pos2(bars.right() + 8.0, y),
            Align2::LEFT_CENTER,
            format!("{db:.0}"),
            font.clone(),
            theme::TEXT_DIM,
        );
    }

    let gap = 3.0;
    let width = (bars.width() - gap) / 2.0;
    for (index, channel) in state.channels.iter().enumerate() {
        let left = bars.left() + index as f32 * (width + gap);
        let bar = Rect::from_min_max(pos2(left, bars.top()), pos2(left + width, bars.bottom()));
        painter.rect_filled(bar, 1.0, theme::PANEL);
        painter.rect_stroke(bar, 1.0, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Outside);
        // Green up to -12 dB, yellow up to -3 dB, red above.
        for (from, to, color) in
            [(FLOOR_DB, -12.0, theme::METER_LOW), (-12.0, -3.0, theme::METER_MID), (-3.0, 0.0, theme::METER_HIGH)]
        {
            let top = channel.level_db.min(to);
            if top > from {
                painter.rect_filled(
                    Rect::from_min_max(pos2(bar.left(), y_of(top)), pos2(bar.right(), y_of(from))),
                    0.0,
                    color,
                );
            }
        }
        if channel.peak_db > FLOOR_DB {
            painter.hline(bar.x_range(), y_of(channel.peak_db), Stroke::new(2.0, theme::TEXT));
        }
        painter.text(
            pos2(bar.center().x, bars.bottom() + 4.0),
            Align2::CENTER_TOP,
            ["L", "R"][index],
            font.clone(),
            theme::TEXT_DIM,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decibel_scale() {
        assert_eq!(to_db(1.0), 0.0);
        assert!((to_db(0.5) + 6.0206).abs() < 1e-3);
        assert_eq!(to_db(0.0), f32::NEG_INFINITY);
        assert_eq!(db_to_fraction(0.0), 1.0);
        assert_eq!(db_to_fraction(-30.0), 0.5);
        assert_eq!(db_to_fraction(-90.0), 0.0);
        assert_eq!(db_to_fraction(6.0), 1.0);
    }

    #[test]
    fn attack_is_instant_and_release_is_gradual() {
        let mut channel = Channel::default();
        channel.update(1.0, 0.016);
        assert_eq!(channel.level_db, 0.0);

        channel.update(0.0, 0.5);
        assert_eq!(channel.level_db, -18.0);
        channel.update(0.0, 10.0);
        assert_eq!(channel.level_db, FLOOR_DB);
    }

    #[test]
    fn peak_is_held_then_falls() {
        let mut channel = Channel::default();
        channel.update(1.0, 0.016);
        channel.update(0.0, 0.5);
        assert_eq!(channel.peak_db, 0.0);

        channel.update(0.0, 1.0);
        assert!(channel.peak_db < 0.0);
        for _ in 0..20 {
            channel.update(0.0, 0.5);
        }
        assert!(channel.is_idle());
    }
}
