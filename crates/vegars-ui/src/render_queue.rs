//! Renders waiting for their turn: they run one after the other, in the
//! background, each on the project as it was when it was asked for.

use std::path::{Path, PathBuf};

use eframe::wgpu;
use egui::{ProgressBar, RichText, Ui};
use vegars_core::ops::precompose::Precomposition;
use vegars_media::VideoEncoder;
use vegars_render::{ExportJob, ExportRequest, Outcome};

use crate::render_dialog::encoder_name;
use crate::theme;

enum State {
    Waiting(Box<ExportRequest>),
    Running(ExportJob),
    Ended(Outcome),
}

/// A render, from the moment it is asked for until it leaves the list.
struct Render {
    path: PathBuf,
    /// The encoder asked for, then the one that did the work.
    encoder: VideoEncoder,
    state: State,
    /// More about how it ended.
    note: String,
    /// The events the file is to replace.
    replaces: Option<Precomposition>,
}

/// A render that just ended.
pub struct Ended {
    pub path: PathBuf,
    pub outcome: Outcome,
    /// What to tell the user.
    pub text: String,
    /// The events the file is to replace.
    pub replaces: Option<Precomposition>,
}

#[derive(Default)]
pub struct RenderQueue {
    renders: Vec<Render>,
}

/// Whether two paths name the same file, as Windows understands them.
pub fn same_file(a: &Path, b: &Path) -> bool {
    let text = |path: &Path| path.to_string_lossy().replace('/', "\\").to_lowercase();
    text(a) == text(b)
}

impl RenderQueue {
    /// Add a render, whose file is to replace the events of `replaces`.
    pub fn push(&mut self, request: ExportRequest, replaces: Option<Precomposition>) {
        self.renders.push(Render {
            path: request.path.clone(),
            encoder: request.settings.encoder,
            state: State::Waiting(Box::new(request)),
            note: String::new(),
            replaces,
        });
    }

    /// Whether a render that has not ended yet writes to `path`.
    pub fn writes_to(&self, path: &Path) -> bool {
        let pending = |render: &&Render| !matches!(render.state, State::Ended(_));
        self.renders.iter().filter(pending).any(|render| same_file(&render.path, path))
    }

    /// The project was left: its precompositions stay files. Another version of
    /// it has the same events, which are not to be replaced.
    pub fn replace_nothing(&mut self) {
        self.renders.iter_mut().for_each(|render| render.replaces = None);
    }

    pub fn is_empty(&self) -> bool {
        self.renders.is_empty()
    }

    /// Whether something is being rendered, or is about to.
    pub fn is_busy(&self) -> bool {
        self.renders.iter().any(|render| !matches!(render.state, State::Ended(_)))
    }

    /// Take note of the render that ended, if one did, and start the next one
    /// on `gpu`. `waker` is called when it ends. To be called every frame.
    pub fn update(
        &mut self,
        gpu: Option<(wgpu::Device, wgpu::Queue)>,
        waker: impl Fn() + Send + 'static,
    ) -> Option<Ended> {
        let ended = self.renders.iter_mut().find_map(Render::collect);
        let running = self.renders.iter().any(|render| matches!(render.state, State::Running(_)));
        if let Some((device, queue)) = gpu.filter(|_| !running) {
            let next = self.renders.iter_mut().find(|render| matches!(render.state, State::Waiting(_)));
            if let Some(render) = next {
                render.start(device, queue, waker);
            }
        }
        ended
    }

    /// Progress of the queue in a few words, while it has work to do.
    pub fn summary(&self) -> Option<String> {
        let progress = self.renders.iter().find_map(|render| match &render.state {
            State::Running(job) => Some(job.progress().fraction()),
            _ => None,
        });
        let waiting = self.renders.iter().filter(|render| matches!(render.state, State::Waiting(_))).count();
        let percent = progress.map(|fraction| format!("Rendu {:.0} %", fraction * 100.0));
        let waiting = (waiting > 0).then(|| format!("{waiting} en attente"));
        let parts: Vec<String> = percent.into_iter().chain(waiting).collect();
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    /// The list, with a button to cancel or remove each render.
    pub fn ui(&mut self, ui: &mut Ui) {
        let mut removed = None;
        egui::ScrollArea::vertical().max_height(180.0).auto_shrink([false, true]).show(ui, |ui| {
            for (index, render) in self.renders.iter_mut().enumerate() {
                ui.push_id(index, |ui| {
                    if render.ui(ui) {
                        removed = Some(index);
                    }
                });
            }
        });
        if let Some(index) = removed {
            self.renders.remove(index);
        }
        let ended = self.renders.iter().filter(|render| matches!(render.state, State::Ended(_))).count();
        if ended > 1 && ui.small_button("Retirer les rendus terminés de la liste").clicked() {
            self.renders.retain(|render| !matches!(render.state, State::Ended(_)));
        }
    }
}

impl Render {
    fn start(&mut self, device: wgpu::Device, queue: wgpu::Queue, waker: impl Fn() + Send + 'static) {
        // Replaced at once: there is no job without a request.
        let waiting = std::mem::replace(&mut self.state, State::Ended(Outcome::Cancelled));
        self.state = match waiting {
            State::Waiting(request) => State::Running(ExportJob::start(device, queue, *request, waker)),
            other => other,
        };
    }

    /// What to tell when the render has just ended.
    fn collect(&mut self) -> Option<Ended> {
        let State::Running(job) = &self.state else { return None };
        let outcome = job.outcome()?;
        let used = job.progress().encoder().unwrap_or(self.encoder);
        let asked = std::mem::replace(&mut self.encoder, used);
        let path = self.path.display();
        let text = match &outcome {
            Outcome::Finished if used != asked => {
                self.note = format!("avec {}, car {} a refusé ce format", encoder_name(used), encoder_name(asked));
                format!("Rendu terminé {} : {path}", self.note)
            }
            Outcome::Finished => format!("Rendu terminé : {path}"),
            Outcome::Cancelled => "Rendu annulé".to_owned(),
            Outcome::Failed(error) => {
                self.note.clone_from(error);
                format!("Rendu impossible : {error}")
            }
        };
        tracing::info!(succeeded = outcome == Outcome::Finished, "render: {text}");
        self.state = State::Ended(outcome.clone());
        Some(Ended { path: self.path.clone(), outcome, text, replaces: self.replaces.take() })
    }

    /// Returns whether the render is to be taken off the list.
    fn ui(&mut self, ui: &mut Ui) -> bool {
        let name = self.path.file_name().unwrap_or(self.path.as_os_str()).to_string_lossy();
        let mut remove = false;
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (button, bar) = match &self.state {
                    State::Waiting(_) => ("Annuler", None),
                    State::Running(job) => ("Annuler", Some(job)),
                    State::Ended(_) => ("Retirer", None),
                };
                if ui.small_button(button).clicked() {
                    match bar {
                        Some(job) => job.progress().cancel(),
                        None => remove = true,
                    }
                }
                match (&self.state, bar) {
                    (_, Some(job)) => {
                        let (done, total) = job.progress().frames();
                        let text = if job.progress().is_measuring() {
                            "Mesure du volume sonore...".to_owned()
                        } else {
                            format!("{done} / {total} images")
                        };
                        ui.add(ProgressBar::new(job.progress().fraction()).text(text).desired_width(220.0));
                    }
                    (State::Ended(outcome), _) => {
                        let (color, text) = match outcome {
                            Outcome::Finished => (theme::METER_LOW, "Terminé"),
                            Outcome::Cancelled => (theme::TEXT_DIM, "Annulé"),
                            Outcome::Failed(_) => (theme::METER_HIGH, "Échec"),
                        };
                        ui.colored_label(color, text);
                    }
                    _ => {
                        ui.colored_label(theme::TEXT_DIM, "En attente");
                    }
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(name.as_ref()).truncate()).on_hover_text(self.path.display().to_string());
                });
            });
        });
        if !self.note.is_empty() {
            ui.label(RichText::new(&self.note).color(theme::TEXT_DIM).small());
        }
        remove
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use vegars_core::{ops, EventContent, Project, Time, TrackKind};
    use vegars_render::PRESETS;

    use super::*;

    fn request(path: PathBuf, seconds: i64) -> ExportRequest {
        let mut project = Project::new("queue");
        (project.settings.width, project.settings.height) = (320, 180);
        let track = project.add_track(TrackKind::Video, "V1");
        let content = EventContent::default_solid_color();
        ops::insert_generated(&mut project, track, "fond", Time::ZERO, Time::from_secs(seconds), content).unwrap();
        let settings = PRESETS[4].settings(&project);
        let range = (Time::ZERO, Time::from_secs(seconds));
        ExportRequest { path, settings, range, project, audio: HashMap::new(), missing: Vec::new() }
    }

    #[test]
    fn renders_run_one_after_the_other() {
        let Some(gpu) = vegars_render::headless_device() else { return };
        let dir = std::env::temp_dir().join(format!("vegars-queue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = ["un.mp4", "long.mp4", "absent/x.mp4", "deux.mp4"].map(|name| dir.join(name));
        let mut queue = RenderQueue::default();
        for (path, seconds) in paths.iter().zip([1, 3600, 1, 1]) {
            queue.push(request(path.clone(), seconds), None);
        }
        assert!(queue.writes_to(&dir.join("UN.mp4")) && queue.is_busy());
        assert_eq!(queue.summary().as_deref(), Some("4 en attente"));

        let mut ended = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(60);
        while queue.is_busy() {
            assert!(Instant::now() < deadline, "{:?}", queue.summary());
            ended.extend(queue.update(Some(gpu.clone()), || {}));
            let running: Vec<&Render> =
                queue.renders.iter().filter(|render| matches!(render.state, State::Running(_))).collect();
            assert!(running.len() <= 1);
            // The long one is cancelled as soon as it starts; the others go on.
            if let [Render { state: State::Running(job), path, .. }] = running.as_slice() {
                if *path == paths[1] {
                    job.progress().cancel();
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        assert_eq!(ended.iter().map(|ended| &ended.path).collect::<Vec<_>>(), paths.iter().collect::<Vec<_>>());
        assert_eq!((&ended[0].outcome, &ended[1].outcome), (&Outcome::Finished, &Outcome::Cancelled));
        assert!(matches!(ended[2].outcome, Outcome::Failed(_)) && ended[3].outcome == Outcome::Finished);
        assert_eq!(paths.map(|path| path.exists()), [true, false, false, true]);
        assert!(!queue.is_empty() && queue.summary().is_none() && !queue.writes_to(&dir.join("un.mp4")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
