mod canvas;
mod color_picker;
mod palette;
mod pressure_graph;
mod project;
mod timeline;
mod tool_options;

pub use canvas::{ActiveCanvas, CanvasPanel};
pub use timeline::TimelinePanel;

use gpui::{App, AppContext as _, Entity, Hsla, SharedString};
use studio_core::document::Document;
use studio_shell::{
    dock::{DockPanel, PanelContent, PanelZone},
    theme::colors,
};

pub const PROJECT: &str = "Project";
pub const CANVAS_PANEL: &str = "Canvas";
pub const TIMELINE: &str = "Timeline";
pub const COLOR_PICKER: &str = "ColorPicker";
pub const PALETTE: &str = "Palette";
pub const TOOL_OPTIONS: &str = "ToolOptions";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PanelKind {
    Project,
    Canvas,
    Timeline,
    ColorPicker,
    Palette,
    ToolOptions,
}

impl PanelKind {
    pub fn background(self) -> Hsla {
        match self {
            PanelKind::Canvas => colors().muted,
            PanelKind::Timeline => colors().secondary,
            _ => colors().surface,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            PanelKind::Project => PROJECT,
            PanelKind::Canvas => CANVAS_PANEL,
            PanelKind::Timeline => TIMELINE,
            PanelKind::ColorPicker => COLOR_PICKER,
            PanelKind::Palette => PALETTE,
            PanelKind::ToolOptions => TOOL_OPTIONS,
        }
    }

    /// Build what this panel renders. Panels that own state get their own view
    /// entity so it survives re-renders and follows the panel between windows.
    pub fn panel(
        self,
        title: impl Into<SharedString>,
        zone: PanelZone,
        cx: &mut App,
    ) -> Entity<DockPanel> {
        let content = self.content(cx);
        DockPanel::new(self.name(), self.background(), title, zone, content, cx)
    }

    pub fn canvas(
        title: impl Into<SharedString>,
        document: Entity<Document>,
        cx: &mut App,
    ) -> Entity<DockPanel> {
        let canvas = cx.new(|cx| CanvasPanel::showing(Some(document), cx));
        DockPanel::new(
            CANVAS_PANEL,
            PanelKind::Canvas.background(),
            title,
            PanelZone::Canvas,
            PanelContent::View(canvas.into()),
            cx,
        )
    }

    pub fn content(self, cx: &mut App) -> PanelContent {
        match self {
            PanelKind::Canvas => PanelContent::View(cx.new(CanvasPanel::new).into()),
            PanelKind::Project => PanelContent::View(cx.new(project::ProjectPanel::new).into()),
            PanelKind::Timeline => PanelContent::View(cx.new(TimelinePanel::new).into()),
            PanelKind::ColorPicker => {
                PanelContent::View(cx.new(color_picker::ColorPickerPanel::new).into())
            }
            PanelKind::Palette => PanelContent::View(cx.new(palette::PalettePanel::new).into()),
            PanelKind::ToolOptions => {
                PanelContent::View(cx.new(tool_options::ToolOptionsPanel::new).into())
            }
        }
    }
}
