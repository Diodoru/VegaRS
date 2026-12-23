//! Project properties: frame size, frame rate and sample rate.

use crate::error::{EditError, EditResult};
use crate::media::VideoStreamInfo;
use crate::project::{Project, ProjectSettings};
use crate::time::FrameRate;

/// How far, relatively, the measured rate of a video may be from a usual
/// frame rate to be taken for it. Phones and screen recorders write files
/// whose average rate wanders around the one they were set to.
const RATE_TOLERANCE: f64 = 0.025;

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

    /// These settings adapted to a video: its frame size and frame rate. What
    /// a project cannot have, such as an enormous picture, stays as it is.
    /// The sample rate is about the export and does not come from the video.
    pub fn matching(&self, video: &VideoStreamInfo) -> Self {
        let sized = Self { width: video.width & !1, height: video.height & !1, ..*self };
        let sized = if sized.validate().is_ok() { sized } else { *self };

        let measured = video.frame_rate.as_f64();
        let distance = |rate: &FrameRate| (rate.as_f64() - measured).abs() / rate.as_f64();
        let usual = FrameRate::STANDARD.into_iter().min_by(|a, b| distance(a).total_cmp(&distance(b)));
        let frame_rate = usual.filter(|rate| distance(rate) <= RATE_TOLERANCE).unwrap_or(video.frame_rate);
        let timed = Self { frame_rate, ..sized };
        if timed.validate().is_ok() {
            timed
        } else {
            sized
        }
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
    fn settings_adapt_to_a_video() {
        let project = ProjectSettings { frame_rate: FrameRate::FPS_25, ..Default::default() };
        let adapted = |width, height, frame_rate| {
            let settings = project.matching(&VideoStreamInfo { turns: 0, width, height, frame_rate });
            settings.validate().unwrap();
            assert_eq!(settings.sample_rate, project.sample_rate);
            (settings.width, settings.height, settings.frame_rate)
        };
        assert_eq!(adapted(2560, 1440, FrameRate::FPS_60), (2560, 1440, FrameRate::FPS_60));
        assert_eq!(adapted(1080, 1920, FrameRate::NTSC_59_94), (1080, 1920, FrameRate::NTSC_59_94));
        // A phone: odd size, and an average rate a little under 30.
        assert_eq!(adapted(607, 1081, FrameRate::new(29_530, 1000)), (606, 1080, FrameRate::NTSC_29_97));
        // Unusual but valid rates are kept, absurd values are not.
        assert_eq!(adapted(640, 480, FrameRate::new(15, 1)), (640, 480, FrameRate::new(15, 1)));
        assert_eq!(adapted(11_520, 5760, FrameRate::new(90_000, 1)), (1920, 1080, FrameRate::FPS_25));
        assert_eq!(adapted(1280, 720, FrameRate { num: 30, den: 0 }), (1280, 720, FrameRate::FPS_25));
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
