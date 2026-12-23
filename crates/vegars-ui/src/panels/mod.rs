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

use egui::emath::Numeric;
use egui::{Slider, SliderClamping};

/// A slider that only changes what the user changes. By default, egui writes the
/// value back at each frame, rounded as it is shown and brought inside the range:
/// just looking at a project would edit it.
pub fn edit_slider<'a, Num: Numeric>(value: &'a mut Num, range: RangeInclusive<Num>) -> Slider<'a> {
    Slider::new(value, range).clamping(SliderClamping::Edits)
}
