//! A single picture of the project, as a render would have it.

use std::sync::Arc;

use vegars_core::{MediaId, Project, Time};
use vegars_media::{FramePool, RgbaImage, VideoFrame};

use crate::compositor::{Compositor, FrameSource};
use crate::scene::build_scene;

/// Frames waited for, as in a render, remembering those that never came.
struct Frames<'a> {
    project: &'a Project,
    pool: FramePool,
    missing: Vec<String>,
}

impl FrameSource for Frames<'_> {
    fn frame(&mut self, media: MediaId, source: Time, _reversed: bool) -> Option<Arc<VideoFrame>> {
        let media = self.project.media(media)?;
        let frame = self.pool.frame(&media.path, source);
        if frame.is_none() && !self.missing.contains(&media.name) {
            self.missing.push(media.name.clone());
        }
        frame
    }

    fn next_picture(&mut self) {
        self.pool.next_picture();
    }
}

/// The picture of `project` at `time`, at the size of the project and from the
/// original files, opaque. It waits for the files to be read: not for the
/// thread of the interface. A picture that lacks something is an error.
pub fn snapshot(device: wgpu::Device, queue: wgpu::Queue, project: &Project, time: Time) -> Result<RgbaImage, String> {
    let mut compositor = Compositor::new(device, queue);
    compositor.resize(project.settings.width, project.settings.height);
    let mut frames = Frames { project, pool: FramePool::default(), missing: Vec::new() };
    compositor.render(&build_scene(project, time), &mut frames, 1.0);
    if !frames.missing.is_empty() {
        return Err(format!("image illisible dans {}", frames.missing.join(", ")));
    }
    let (width, height) = compositor.size();
    let mut pixels = compositor.read_pixels();
    if pixels.is_empty() {
        return Err("la carte graphique n'a pas rendu l'image".to_owned());
    }
    pixels.iter_mut().skip(3).step_by(4).for_each(|alpha| *alpha = 255);
    Ok(RgbaImage { width, height, pixels })
}

#[cfg(test)]
mod tests {
    use vegars_core::{EventContent, EventSpec, TrackKind};

    use super::*;
    use crate::testutil::device;

    #[test]
    fn it_is_the_picture_at_the_size_of_the_project() {
        let Some((device, queue)) = device() else { return };
        let mut project = Project::new("photo");
        (project.settings.width, project.settings.height) = (320, 180);
        let track = project.add_track(TrackKind::Video, "V");
        for (start, color) in [(0, [255, 0, 0, 255]), (1, [0, 0, 255, 255])] {
            let color = EventContent::SolidColor { color };
            let (start, length) = (Time::from_secs(start), Time::from_secs(1));
            vegars_core::ops::insert_generated(&mut project, track, "c", start, length, color).unwrap();
        }
        // Half opaque: it lies on black, and the file is opaque.
        project.track_mut(track).unwrap().level = 0.5;
        let taken = |project: &Project, time| snapshot(device.clone(), queue.clone(), project, time);
        for (millis, expected) in [(999, [128, 0, 0, 255]), (1000, [0, 0, 128, 255]), (5000, [0, 0, 0, 255])] {
            let picture = taken(&project, Time::from_millis(millis)).unwrap();
            assert_eq!((picture.width, picture.height, picture.pixels.len()), (320, 180, 320 * 180 * 4));
            let centre = &picture.pixels[(90 * 320 + 160) * 4..][..4];
            assert!(centre.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1), "{centre:?} at {millis} ms");
        }

        // A file that cannot be read is told, not shown as black.
        let video =
            vegars_core::VideoStreamInfo { width: 64, height: 36, frame_rate: project.settings.frame_rate, turns: 0 };
        let media = project.add_media("Z:/vegars/gone.mp4", Time::from_secs(9), Some(video), []);
        let spec = EventSpec {
            name: "clip".into(),
            media: Some(media),
            start: Time::from_secs(6),
            length: Time::from_secs(1),
            source_offset: Time::ZERO,
        };
        project.add_event(track, spec).unwrap();
        assert!(taken(&project, Time::from_millis(6500)).unwrap_err().contains("gone.mp4"));
        assert!(taken(&project, Time::ZERO).is_ok(), "only what shows matters");
    }

    #[test]
    fn it_is_the_picture_of_a_render() {
        use crate::export::{export, ExportRequest, Outcome, Progress, PRESETS};
        let Some((device, queue)) = device() else { return };
        let mut project = Project::new("photo");
        (project.settings.width, project.settings.height) = (320, 180);
        let tracks = ["Titres", "V"].map(|name| project.add_track(TrackKind::Video, name));
        let contents = [EventContent::default_text(), EventContent::SolidColor { color: [40, 120, 200, 255] }];
        for (track, content) in tracks.into_iter().zip(contents) {
            vegars_core::ops::insert_generated(&mut project, track, "c", Time::ZERO, Time::from_secs(2), content)
                .unwrap();
        }
        // It fades: the instant matters.
        project.track_mut(tracks[1]).unwrap().events[0].fade_in.length = Time::from_secs(2);
        let path = std::env::temp_dir().join(format!("vegars-snapshot-{}.mp4", std::process::id()));
        let request = ExportRequest {
            path: path.clone(),
            settings: PRESETS[4].settings(&project),
            range: (Time::ZERO, Time::from_secs(2)),
            project: project.clone(),
            audio: Default::default(),
            missing: Vec::new(),
        };
        assert_eq!(export(device.clone(), queue.clone(), &request, &Progress::default()), Outcome::Finished);
        let mut reader = vegars_media::VideoReader::open(&path).unwrap();
        for index in [5, 30] {
            let rendered = reader.frame_at(index).unwrap().unwrap().to_rgba(320);
            let time = Time::from_frames(index, project.settings.frame_rate);
            let taken = snapshot(device.clone(), queue.clone(), &project, time).unwrap();
            let differences = taken.pixels.iter().zip(&rendered.pixels).map(|(a, b)| u64::from(a.abs_diff(*b)));
            let average = differences.sum::<u64>() as f64 / taken.pixels.len() as f64;
            assert!(average < 2.0, "frame {index}: {average}");
        }
        drop(reader);
        std::fs::remove_file(&path).unwrap();
    }
}
