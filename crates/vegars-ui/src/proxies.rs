//! The proxies of the project media: asked for when the preview uses them,
//! and shown in its place. The project itself never mentions them, so that
//! exports, saved files and other editors only know the originals.

use std::path::{Path, PathBuf};

use vegars_media::{ProxyLibrary, ProxySize, ProxyState};

use crate::editor::Editor;
use crate::panels::explorer::EntryKind;
use crate::panels::media::media_kind;

pub fn size_name(size: ProxySize) -> &'static str {
    match size {
        ProxySize::P540 => "540p",
        ProxySize::P720 => "720p",
    }
}

impl Editor {
    /// The proxies, when the preview uses them.
    pub fn active_proxies(&self) -> Option<&ProxyLibrary> {
        self.proxies.as_ref().filter(|_| self.use_proxies)
    }

    /// The videos of the project that a proxy makes lighter, with their
    /// length in frames.
    fn heavy_media(&self, size: ProxySize) -> Vec<(PathBuf, i64)> {
        let videos = self.project.media.iter().filter(|media| media_kind(media) == EntryKind::Video);
        videos
            .filter_map(|media| {
                let video = media.video.filter(|video| size.is_useful_for(video.width, video.height))?;
                self.library.get(&media.path)?;
                let frames = media.duration.as_secs_f64() * video.frame_rate.as_f64();
                Some((media.path.clone(), frames.round() as i64))
            })
            .collect()
    }

    /// Ask for the proxies that are missing; call once per frame.
    pub fn sync_proxies(&self) {
        let Some(proxies) = self.active_proxies() else { return };
        // Playback needs the disk and the graphics card more.
        proxies.set_paused(self.is_playing());
        for (path, frames) in self.heavy_media(proxies.size()) {
            proxies.request(&path, frames);
        }
    }

    pub fn toggle_proxies(&mut self) {
        let Some(proxies) = &self.proxies else {
            self.status = "Proxys indisponibles : le dossier de cache est introuvable".to_owned();
            return;
        };
        self.use_proxies = !self.use_proxies;
        if !self.use_proxies {
            proxies.stop();
        }
        self.status = match self.use_proxies {
            true => format!("Aperçu en proxys {} (le rendu utilise toujours les originaux)", size_name(proxies.size())),
            false => "Aperçu avec les fichiers originaux".to_owned(),
        };
    }

    /// How far the proxies are, for the preview monitor. `None` when they are
    /// not used or when nothing in the project needs one.
    pub fn proxy_summary(&self) -> Option<String> {
        let proxies = self.active_proxies()?;
        let size = proxies.size();
        let states: Vec<_> = self.heavy_media(size).iter().map(|(path, _)| proxies.state(path)).collect();
        let ready = states.iter().filter(|state| matches!(state, Some(ProxyState::Ready(_)))).count();
        let working = states.iter().find_map(|state| match state {
            Some(ProxyState::Working(done)) => Some(*done),
            _ => None,
        });
        let name = size_name(size);
        match (states.len(), working) {
            (0, _) => None,
            (all, _) if ready == all => Some(format!("proxys {name}")),
            (all, Some(done)) => Some(format!("proxys {name} : {ready}/{all}, en cours {:.0} %", done * 100.0)),
            (all, None) => Some(format!("proxys {name} : {ready}/{all}")),
        }
    }

    /// Where the proxy of a media is at, in words.
    pub fn proxy_hint(&self, media: &Path) -> Option<String> {
        Some(match self.active_proxies()?.state(media)? {
            ProxyState::Waiting => "Proxy : en attente".to_owned(),
            ProxyState::Working(done) => format!("Proxy : {:.0} %", done * 100.0),
            ProxyState::Ready(_) => "Proxy : prêt".to_owned(),
            ProxyState::Failed => "Proxy : impossible, l'original est utilisé".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use vegars_core::{FrameRate, Time, VideoStreamInfo};
    use vegars_media::MediaCache;

    use super::*;

    #[test]
    fn only_heavy_videos_that_are_online_are_asked_for() {
        let folder = std::env::temp_dir().join(format!("vegars-ui-proxies-{}", std::process::id()));
        let mut editor = Editor::default();
        editor.toggle_proxies();
        assert!(!editor.use_proxies, "without a cache there are no proxies");

        editor.proxies = Some(ProxyLibrary::new(Arc::new(MediaCache::new(&folder, u64::MAX)), ProxySize::P540));
        editor.toggle_proxies();
        assert!(editor.use_proxies && editor.active_proxies().is_some());
        let video = |width, height| Some(VideoStreamInfo { turns: 0, width, height, frame_rate: FrameRate::FPS_25 });
        editor.project.add_media("Z:/vegars/gone/4k.mp4", Time::from_secs(2), video(3840, 2160), None);
        editor.project.add_media("Z:/vegars/gone/photo.png", Time::ZERO, video(6000, 4000), None);
        editor.project.add_media("Z:/vegars/gone/voix.wav", Time::from_secs(2), None, None);
        // Nothing was read yet: the files may be missing.
        editor.sync_proxies();
        assert_eq!(editor.proxy_summary(), None);
        assert_eq!(editor.proxy_hint(Path::new("Z:/vegars/gone/4k.mp4")), None);
        editor.toggle_proxies();
        assert!(editor.active_proxies().is_none());
        drop(editor);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
