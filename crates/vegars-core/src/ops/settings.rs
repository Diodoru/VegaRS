//! Project properties: frame size, frame rate and sample rate.

use crate::error::{EditError, EditResult};
use crate::project::{Project, ProjectSettings};

impl ProjectSettings {
    /// Smallest and largest side of the frame, in pixels.
    pub const SIZE_RANGE: (u32, u32) = (16, 8192);
    /// Sample rates a project can be exported at.
    pub const SAMPLE_RATES: [u32; 2] = [44_100, 48_000];

    /// Whether a project can have these settings, and if not, why.
    pub fn validate(&self) -> EditResult<()> {
        let (min, max) = Self::SIZE_RANGE;
        let sides = [self.width, self.height];
        if sides.iter().any(|side| !(min..=max).contains(side)) {
            return Err(EditError::InvalidSettings("the frame size is out of range"));
        }
        if sides.iter().any(|side| side % 2 != 0) {
            return Err(EditError::InvalidSettings("video encoders need an even width and height"));
        }
        if self.frame_rate.den == 0 || !(1.0..=240.0).contains(&self.frame_rate.as_f64()) {
            return Err(EditError::InvalidSettings("the frame rate is out of range"));
        }
        if !Self::SAMPLE_RATES.contains(&self.sample_rate) {
            return Err(EditError::InvalidSettings("unsupported sample rate"));
        }
        Ok(())
    }
}

/// Change the properties of the project. Events stay where they are: the
/// timeline does not depend on the frame rate.
pub fn set_project_settings(project: &mut Project, settings: ProjectSettings) -> EditResult<()> {
    settings.validate()?;
    if project.settings == settings {
        return Err(EditError::NothingToDo("the project already has these properties"));
    }
    project.settings = settings;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::*;
    use crate::time::FrameRate;

    #[test]
    fn settings_change_without_moving_events() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 1.0 / 3.0, 5.0);
        let before = span(&project, event);
        let wanted = ProjectSettings { width: 1080, height: 1920, frame_rate: FrameRate::FPS_60, sample_rate: 44_100 };

        set_project_settings(&mut project, wanted).unwrap();

        assert_eq!(project.settings, wanted);
        assert_eq!(span(&project, event), before);
        assert!(matches!(set_project_settings(&mut project, wanted), Err(EditError::NothingToDo(_))));
    }

    #[test]
    fn unusable_settings_are_refused() {
        let mut project = Project::new("test");
        let good = project.settings;
        for bad in [
            ProjectSettings { width: 8, ..good },
            ProjectSettings { height: 9000, ..good },
            ProjectSettings { width: 1921, ..good },
            ProjectSettings { frame_rate: FrameRate::new(1000, 1), ..good },
            ProjectSettings { frame_rate: FrameRate { num: 25, den: 0 }, ..good },
            ProjectSettings { sample_rate: 12_345, ..good },
        ] {
            assert!(matches!(set_project_settings(&mut project, bad), Err(EditError::InvalidSettings(_))), "{bad:?}");
        }
        assert_eq!(project.settings, good);
    }
}
