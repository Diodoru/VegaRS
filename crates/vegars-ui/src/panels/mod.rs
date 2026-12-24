//! Contents of the dockable tabs other than the timeline.

pub mod explorer;
pub mod handles;
pub mod keys;
pub mod looks;
pub mod media;
pub mod meter;
pub mod overlay;
pub mod preview;
pub mod scopes;
pub mod transitions;
pub mod trimmer;
pub mod video_fx;

use std::ops::RangeInclusive;

use egui::{InputState, PointerButton, Response, Slider, SliderClamping, Ui};

use crate::editor::Editor;

/// A number as it is typed, with a decimal point or a comma.
pub fn parse_number(text: &str) -> Option<f64> {
    let text: String = text.chars().filter(|letter| !letter.is_whitespace()).collect();
    text.replace(',', ".").replace('\u{2212}', "-").parse().ok()
}

/// A slider that only changes what the user changes, shown with `decimals`. By
/// default, egui writes the value back at each frame, rounded as it is shown and
/// brought inside the range: just looking at a project would edit it. Leaving
/// its number without typing anything would round it too.
pub fn edit_slider(value: &mut f32, range: RangeInclusive<f32>, decimals: i32) -> Slider<'_> {
    // Closer than that, it is the same number on the screen.
    let rounding = 0.501 * 10.0_f64.powi(-decimals);
    let range = f64::from(*range.start())..=f64::from(*range.end());
    let slider = Slider::from_get_set(range, move |edited| {
        if let Some(edited) = edited.filter(|edited| (edited - f64::from(*value)).abs() > rounding) {
            *value = edited as f32;
        }
        f64::from(*value)
    });
    slider.clamping(SliderClamping::Edits).max_decimals(decimals as usize).custom_parser(parse_number)
}

/// Show a slider that a double-click brings back to its neutral value. A number
/// typed in it is an undo step, as is each drag (see [`crate::dock::show`]).
pub fn add_slider(ui: &mut Ui, editor: &mut Editor, slider: Slider<'_>) -> Response {
    let response = ui.add(slider).on_hover_text("Double-clic pour revenir à la valeur neutre");
    if response.gained_focus() {
        editor.end_live();
    }
    response
}

/// Whether a slider was double-clicked, on its number or on its rail. The rail
/// only senses drags: egui does not tell of its double-clicks.
pub fn is_reset(slider: &Response) -> bool {
    let double_click = |input: &InputState| input.pointer.button_double_clicked(PointerButton::Primary);
    slider.enabled() && slider.contains_pointer() && slider.ctx.input(double_click)
}
