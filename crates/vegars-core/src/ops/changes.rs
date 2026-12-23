//! Changing one setting of several events at once. They are shown the settings
//! of the first one: only what the user changed there goes to the others, which
//! keep the rest of their own.

use crate::error::{EditError, EditResult};
use crate::event::{EventContent, TextStyle};
use crate::fx::{VideoFx, Wheels};
use crate::ids::EventId;
use crate::keying::ChromaKey;
use crate::lut::LutUse;
use crate::mask::Mask;
use crate::ops::edit::for_each_event;
use crate::project::Project;
use crate::transform::Transform2D;

/// Give `own` the value of `to` if it is not that of `from`.
fn pass<T: PartialEq + Clone>(own: &mut T, from: &T, to: &T) {
    if from != to {
        own.clone_from(to);
    }
}

/// Give the events what changed from the effects `from` to the effects `to`.
/// Those animated by keyframes keep following them.
pub fn change_event_fx(project: &mut Project, ids: &[EventId], from: &VideoFx, to: &VideoFx) -> EditResult<()> {
    // Every field by name: a new one cannot be forgotten.
    let VideoFx { exposure, contrast, saturation, temperature, tint, blur, wheels, key, mask, lut } = to;
    let Wheels { lift, gamma, gain } = wheels;
    let ChromaKey { enabled, color, tolerance, softness, spill } = key;
    let Mask { shape, center, size, rotation, feather, inverted } = mask;
    for_each_event(project, ids, |event| {
        let own = &mut event.fx;
        pass(&mut own.exposure, &from.exposure, exposure);
        pass(&mut own.contrast, &from.contrast, contrast);
        pass(&mut own.saturation, &from.saturation, saturation);
        pass(&mut own.temperature, &from.temperature, temperature);
        pass(&mut own.tint, &from.tint, tint);
        pass(&mut own.blur, &from.blur, blur);
        pass(&mut own.wheels.lift, &from.wheels.lift, lift);
        pass(&mut own.wheels.gamma, &from.wheels.gamma, gamma);
        pass(&mut own.wheels.gain, &from.wheels.gain, gain);
        pass(&mut own.key.enabled, &from.key.enabled, enabled);
        pass(&mut own.key.color, &from.key.color, color);
        pass(&mut own.key.tolerance, &from.key.tolerance, tolerance);
        pass(&mut own.key.softness, &from.key.softness, softness);
        pass(&mut own.key.spill, &from.key.spill, spill);
        pass(&mut own.mask.shape, &from.mask.shape, shape);
        pass(&mut own.mask.center, &from.mask.center, center);
        pass(&mut own.mask.size, &from.mask.size, size);
        pass(&mut own.mask.rotation, &from.mask.rotation, rotation);
        pass(&mut own.mask.feather, &from.mask.feather, feather);
        pass(&mut own.mask.inverted, &from.mask.inverted, inverted);
        match (from.lut, *lut, &mut own.lut) {
            // How much of a LUT applies is not which one it is.
            (Some(before), Some(after), Some(own)) if before.id == after.id => {
                pass(&mut own.amount, &before.amount, &after.amount);
            }
            (Some(LutUse { id: before, .. }), Some(LutUse { id: after, .. }), None) if before == after => {}
            (_, _, own) => pass(own, &from.lut, lut),
        }
        event.fx = event.fx.clamped();
    })
}

/// Give the events what changed from the pan/crop `from` to the pan/crop `to`.
pub fn change_event_transform(
    project: &mut Project,
    ids: &[EventId],
    from: &Transform2D,
    to: &Transform2D,
) -> EditResult<()> {
    let Transform2D { position, scale, rotation } = to;
    for_each_event(project, ids, |event| {
        let own = &mut event.transform;
        for axis in 0..2 {
            pass(&mut own.position[axis], &from.position[axis], &position[axis]);
            pass(&mut own.scale[axis], &from.scale[axis], &scale[axis]);
        }
        pass(&mut own.rotation, &from.rotation, rotation);
        event.transform = event.transform.clamped();
    })
}

/// Give the titles among the events what changed from the look of the title
/// `from` to that of the title `to`. Their texts stay.
pub fn change_title_look(
    project: &mut Project,
    ids: &[EventId],
    from: &EventContent,
    to: &EventContent,
) -> EditResult<()> {
    let (
        EventContent::Text { size, color, position, style, .. },
        EventContent::Text { size: new_size, color: new_color, position: new_position, style: new_style, .. },
    ) = (from, to)
    else {
        return Err(EditError::NothingToDo("not the look of a title"));
    };
    let TextStyle { font, align, outline_width, outline_color, shadow_offset, shadow_opacity } = new_style;
    for_each_event(project, ids, |event| {
        let EventContent::Text { size: own_size, color: own_color, position: own_position, style: own, .. } =
            &mut event.content
        else {
            return;
        };
        pass(own_size, size, new_size);
        pass(own_color, color, new_color);
        for axis in 0..2 {
            pass(&mut own_position[axis], &position[axis], &new_position[axis]);
            pass(&mut own.shadow_offset[axis], &style.shadow_offset[axis], &shadow_offset[axis]);
        }
        pass(&mut own.font, &style.font, font);
        pass(&mut own.align, &style.align, align);
        pass(&mut own.outline_width, &style.outline_width, outline_width);
        pass(&mut own.outline_color, &style.outline_color, outline_color);
        pass(&mut own.shadow_opacity, &style.shadow_opacity, shadow_opacity);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mask::MaskShape;
    use crate::project::testutil::*;

    #[test]
    fn only_the_setting_that_was_touched_goes_to_the_others() {
        let (mut project, track) = project_with_track();
        let ids = [add(&mut project, track, 0.0, 5.0), add(&mut project, track, 10.0, 5.0)];
        let lut = LutUse { id: project.add_lut("a.cube".into()), amount: 1.0 };
        let own = [
            VideoFx { exposure: 1.0, lut: Some(lut), ..Default::default() },
            VideoFx {
                contrast: 0.4,
                mask: Mask { shape: MaskShape::Ellipse, ..Default::default() },
                ..Default::default()
            },
        ];
        for (id, fx) in ids.iter().zip(own) {
            let event = project.event_mut(*id).unwrap();
            event.fx = fx;
            event.transform = Transform2D { rotation: fx.exposure * 10.0, ..Default::default() };
        }
        let fx = |project: &Project, index: usize| project.event(ids[index]).unwrap().fx;

        change_event_fx(&mut project, &ids, &own[0], &VideoFx { saturation: 0.5, ..own[0] }).unwrap();
        assert_eq!([0, 1].map(|index| fx(&project, index)), own.map(|fx| VideoFx { saturation: 0.5, ..fx }));
        // Less of a LUT the second one does not have, then no LUT at all.
        let less = VideoFx { lut: Some(LutUse { amount: 0.3, ..lut }), ..own[0] };
        change_event_fx(&mut project, &ids, &own[0], &less).unwrap();
        assert_eq!([0, 1].map(|index| fx(&project, index).lut.map(|lut| lut.amount)), [Some(0.3), None]);
        change_event_fx(&mut project, &ids, &VideoFx::default(), &VideoFx { lut: Some(lut), ..Default::default() })
            .unwrap();
        assert_eq!([0, 1].map(|index| fx(&project, index).lut), [Some(lut); 2]);

        let from = Transform2D { rotation: 10.0, ..Default::default() };
        let to = Transform2D { position: [0.25, 0.0], ..from };
        change_event_transform(&mut project, &ids, &from, &to).unwrap();
        let placed = ids.map(|id| project.event(id).unwrap().transform);
        assert_eq!(placed.map(|own| (own.position, own.rotation)), [([0.25, 0.0], 10.0), ([0.25, 0.0], 0.0)]);
    }

    #[test]
    fn titles_keep_their_text_and_what_was_not_touched() {
        let (mut project, track) = project_with_track();
        let title = |text: &str, size: f32, x: f32| {
            let EventContent::Text { color, style, .. } = EventContent::default_text() else { unreachable!() };
            EventContent::Text { text: text.to_owned(), size, color, position: [x, 0.9], style }
        };
        let own = [title("un", 0.1, 0.5), title("deux", 0.2, 0.1)];
        let mut ids: Vec<EventId> = Vec::new();
        for (index, content) in own.iter().enumerate() {
            let id = add(&mut project, track, index as f64 * 10.0, 5.0);
            project.event_mut(id).unwrap().content = content.clone();
            ids.push(id);
        }
        change_title_look(&mut project, &ids, &own[0], &title("un", 0.1, 0.7)).unwrap();
        let contents: Vec<_> = ids.iter().map(|id| project.event(*id).unwrap().content.clone()).collect();
        assert_eq!(contents, [title("un", 0.1, 0.7), title("deux", 0.2, 0.7)]);
    }
}
