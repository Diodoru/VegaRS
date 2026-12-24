//! Dockable workspace reproducing the default Vegas Pro 16 layout.
//!
//! ```text
//! +--------------------------+--------------------------+-----+
//! | Explorer | Project Media |                          |  M  |
//! | Transitions | Video FX   |     Preview monitor      |  a  |
//! | Trimmer | Scopes         |                          |     |
//! |                          |     transport, timecode  |  s  |
//! +--------------------------+--------------------------+--t--+
//! |                       Timeline                            |
//! +-----------------------------------------------------------+
//! ```

use std::time::Instant;

use egui::{Id, Ui, WidgetText};
use egui_dock::{DockArea, DockState, NodeIndex, NodePath, Style, SurfaceIndex, TabViewer};

use crate::editor::{Editor, Leave};
use crate::import::Placement;
use crate::panels::explorer::{ExplorerAction, ExplorerState};
use crate::panels::media::MediaPanelState;
use crate::panels::meter::MeterState;
use crate::panels::scopes::ScopesState;
use crate::panels::{explorer, media, meter, preview, scopes, transitions, trimmer, video_fx};
use crate::preview_gpu::PreviewRenderer;
use crate::theme;
use crate::timeline::TimelinePanel;
use crate::trimmer::{TrimRequest, Trimmer};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Tab {
    Explorer,
    ProjectMedia,
    Transitions,
    VideoFx,
    Trimmer,
    Preview,
    Scopes,
    MasterBus,
    Timeline,
}

impl Tab {
    pub fn title(self) -> &'static str {
        match self {
            Tab::Explorer => "Explorateur",
            Tab::ProjectMedia => "Médias du projet",
            Tab::Transitions => "Transitions",
            Tab::VideoFx => "Effets / Pan-Crop",
            Tab::Trimmer => "Trimmer",
            Tab::Preview => "Aperçu vidéo",
            Tab::Scopes => "Oscilloscopes",
            Tab::MasterBus => "Master",
            Tab::Timeline => "Timeline",
        }
    }

    /// Tabs whose content paints edge to edge, without padding.
    fn is_canvas(self) -> bool {
        matches!(self, Tab::Timeline | Tab::Preview | Tab::MasterBus | Tab::Trimmer)
    }
}

/// The default arrangement of the tabs.
pub fn default_layout() -> DockState<Tab> {
    let mut state = DockState::new(vec![
        Tab::Explorer,
        Tab::ProjectMedia,
        Tab::Transitions,
        Tab::VideoFx,
        Tab::Trimmer,
        Tab::Scopes,
    ]);
    let surface = state.main_surface_mut();
    let [top, _timeline] = surface.split_below(NodeIndex::root(), 0.46, vec![Tab::Timeline]);
    let [_tabs, preview] = surface.split_right(top, 0.36, vec![Tab::Preview]);
    surface.split_right(preview, 0.9, vec![Tab::MasterBus]);
    state
}

impl Tab {
    pub const ALL: [Tab; 9] = [
        Tab::Explorer,
        Tab::ProjectMedia,
        Tab::Transitions,
        Tab::VideoFx,
        Tab::Trimmer,
        Tab::Preview,
        Tab::Scopes,
        Tab::MasterBus,
        Tab::Timeline,
    ];
}

/// A layout as text, to keep in the user configuration. The format is RON
/// rather than JSON because a layout holds infinite rectangles until it has
/// been shown once, which JSON cannot represent.
pub fn layout_to_text(dock: &DockState<Tab>) -> Option<String> {
    ron::to_string(dock).ok()
}

/// Rebuild a layout saved by [`layout_to_text`]. `None` if it cannot be read,
/// or holds a tab twice. Tabs it lacks, because they did not exist when it was
/// saved, join the first group: no panel is ever out of reach.
pub fn layout_from_text(text: &str) -> Option<DockState<Tab>> {
    let mut dock: DockState<Tab> = ron::from_str(text).ok()?;
    let tabs: Vec<Tab> = dock.iter_all_tabs().map(|(_, tab)| *tab).collect();
    let once = |tab: &Tab| tabs.iter().filter(|other| *other == tab).count() == 1;
    if tabs.is_empty() || !tabs.iter().all(once) {
        return None;
    }
    // In a damaged one, the focus may be on a window that is not there, which would
    // stop the application. On a group that does not exist, it is nowhere.
    dock.set_focused_node_and_surface(NodePath::new(SurfaceIndex::main(), NodeIndex(usize::MAX)));
    let front = dock.find_tab(&tabs[0]);
    for missing in Tab::ALL.into_iter().filter(|tab| !tabs.contains(tab)) {
        dock.push_to_first_leaf(missing);
    }
    // The newcomers do not hide what was shown.
    if let Some(front) = front {
        dock.set_active_tab(front).ok()?;
    }
    Some(dock)
}

/// State owned by the tabs themselves.
#[derive(Default)]
pub struct Panels {
    pub timeline: TimelinePanel,
    pub explorer: ExplorerState,
    pub media: MediaPanelState,
    /// GPU renderer of the preview monitor; `None` without a `wgpu` device.
    pub preview: Option<PreviewRenderer>,
    pub meter: MeterState,
    pub trimmer: Trimmer,
    pub scopes: ScopesState,
}

struct Viewer<'a> {
    editor: &'a mut Editor,
    panels: &'a mut Panels,
    now: Instant,
}

impl TabViewer for Viewer<'_> {
    type Tab = Tab;

    fn id(&mut self, tab: &mut Tab) -> Id {
        Id::unique(("vegars_tab", *tab))
    }

    fn title(&mut self, tab: &mut Tab) -> WidgetText {
        tab.title().into()
    }

    fn ui(&mut self, ui: &mut Ui, tab: &mut Tab) {
        match tab {
            Tab::Explorer => match explorer::show(ui, &mut self.panels.explorer, &self.editor.thumbnails) {
                Some(ExplorerAction::Import(path)) => {
                    let placement = Placement { at: self.editor.cursor, track_index: None };
                    self.editor.import_media(path, Some(placement));
                }
                Some(ExplorerAction::Trim(path)) => self.editor.trim_request = Some(TrimRequest::whole(path)),
                Some(ExplorerAction::OpenProject(path)) => {
                    self.editor.leave_request = Some(Leave::Open(path));
                }
                None => {}
            },
            Tab::ProjectMedia => media::show(ui, self.editor, &mut self.panels.media),
            Tab::Transitions => transitions::show(ui, self.editor),
            Tab::VideoFx => video_fx::show(ui, self.editor, self.now),
            Tab::Trimmer => {
                trimmer::show(ui, &mut self.panels.trimmer, self.panels.preview.as_ref(), self.editor, self.now);
            }
            Tab::Preview => preview::show(ui, self.editor, self.now, self.panels.preview.as_mut()),
            Tab::Scopes => scopes::show(ui, &mut self.panels.scopes, self.panels.preview.as_ref()),
            Tab::MasterBus => meter::show(ui, &mut self.panels.meter, self.editor, self.now),
            Tab::Timeline => self.panels.timeline.show(ui, self.editor, self.now),
        }
    }

    fn is_closeable(&self, _tab: &Tab) -> bool {
        false
    }

    fn scroll_bars(&self, _tab: &Tab) -> [bool; 2] {
        [false, false]
    }

    fn tab_style_override(&self, tab: &Tab, global: &egui_dock::TabStyle) -> Option<egui_dock::TabStyle> {
        tab.is_canvas().then(|| {
            let mut style = global.clone();
            style.tab_body.inner_margin = egui::Margin::ZERO;
            style.tab_body.bg_fill = theme::TIMELINE_BG;
            style
        })
    }
}

pub fn show(ui: &mut Ui, dock: &mut DockState<Tab>, editor: &mut Editor, panels: &mut Panels, now: Instant) {
    // Each press begins a gesture of its own. Here, before any panel edits: at the
    // release, a panel would cut what the next ones still change.
    if ui.input(|input| input.pointer.any_pressed()) {
        editor.end_live();
    }
    let mut style = Style::from_egui(ui.style().as_ref());
    style.tab_bar.bg_fill = theme::TIMELINE_BG;
    style.tab_bar.hline_color = theme::BORDER;
    style.tab.tab_body.bg_fill = theme::PANEL;
    style.tab.tab_body.stroke = egui::Stroke::new(1.0, theme::BORDER);
    style.separator.color_idle = theme::TIMELINE_BG;
    style.separator.color_hovered = theme::ACCENT;
    style.separator.color_dragged = theme::ACCENT;
    style.overlay.selection_color = theme::ACCENT.gamma_multiply(0.4);

    DockArea::new(dock)
        .style(style)
        .show_leaf_close_all_buttons(false)
        .show_leaf_collapse_buttons(false)
        .show_inside(ui, &mut Viewer { editor, panels, now });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_survive_a_round_trip_through_the_configuration() {
        let mut dock = default_layout();
        // Something the user did: bring another tab to the front.
        let tab = dock.find_tab(&Tab::Transitions).unwrap();
        dock.set_active_tab(tab).unwrap();

        let text = layout_to_text(&dock).unwrap();
        let restored = layout_from_text(&text).unwrap();

        assert_eq!(layout_to_text(&restored), Some(text));
        assert_eq!(restored.iter_all_tabs().count(), Tab::ALL.len());
        assert_eq!(restored.find_tab(&Tab::Transitions), dock.find_tab(&Tab::Transitions));
    }

    #[test]
    fn incomplete_or_foreign_layouts_are_refused() {
        assert!(layout_from_text("(not: \"a layout\")").is_none());
        assert!(layout_from_text("").is_none());
        let twice: DockState<Tab> = DockState::new(vec![Tab::Timeline, Tab::Preview, Tab::Timeline]);
        assert!(layout_from_text(&layout_to_text(&twice).unwrap()).is_none());
    }

    #[test]
    fn a_focus_on_a_window_that_is_not_there_does_no_harm() {
        let text = layout_to_text(&default_layout()).unwrap();
        let damaged = text.replace("focused_surface:None", "focused_surface:Some((1))");
        assert_ne!(damaged, text);
        // What is looked at first when the layout is shown.
        assert_eq!(layout_from_text(&damaged).unwrap().focused_leaf(), None);
    }

    #[test]
    fn a_layout_saved_before_a_tab_existed_gets_it() {
        let partial: DockState<Tab> = DockState::new(vec![Tab::Timeline, Tab::Preview]);
        let completed = layout_from_text(&layout_to_text(&partial).unwrap()).unwrap();
        let mut tabs: Vec<Tab> = completed.iter_all_tabs().map(|(_, tab)| *tab).collect();
        tabs.sort_by_key(|tab| *tab as u8);
        assert_eq!(tabs, Tab::ALL);
    }

    #[test]
    fn default_layout_contains_every_tab_once() {
        let state = default_layout();
        let mut tabs: Vec<Tab> = state.iter_all_tabs().map(|(_, tab)| *tab).collect();
        tabs.sort_by_key(|tab| *tab as u8);
        assert_eq!(
            tabs,
            vec![
                Tab::Explorer,
                Tab::ProjectMedia,
                Tab::Transitions,
                Tab::VideoFx,
                Tab::Trimmer,
                Tab::Preview,
                Tab::Scopes,
                Tab::MasterBus,
                Tab::Timeline
            ]
        );
    }
}
