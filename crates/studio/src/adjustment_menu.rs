use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, App, AppContext as _, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Render, Styled, Window, actions, div, px,
};
use gpui_base::{
    Button, Dialog, DialogBackdrop, DialogPopup, DialogTitle,
    input::{Input, InputBase, InputState},
};
use studio_core::{
    document::Document,
    layer::{
        LayerId, LayerKind,
        adjustment::{Adjustment, CurvePoint},
    },
    operation::{LayerChange, NewLayer, NewLayerKind, OperationKind},
};
use studio_shell::{
    menu::DropdownMenu,
    theme::{colors, radius},
};

use crate::{
    documents::{DocumentManager, edit_document},
    workspace::Workspace,
};

actions!(
    studio,
    [
        NewBrightnessContrastLayer,
        NewLevelsLayer,
        NewCurvesLayer,
        NewExposureLayer,
        NewVibranceLayer,
        NewHueSaturationLayer,
        NewBlackAndWhiteLayer,
        NewPhotoFilterLayer,
        NewChannelMixerLayer,
        NewInvertLayer,
        NewPosterizeLayer,
        NewThresholdLayer,
        NewGradientMapLayer,
        AdjustmentSettings,
    ]
);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &NewBrightnessContrastLayer, cx| add_adjustment(0, cx));
    cx.on_action(|_: &NewLevelsLayer, cx| add_adjustment(1, cx));
    cx.on_action(|_: &NewCurvesLayer, cx| add_adjustment(2, cx));
    cx.on_action(|_: &NewExposureLayer, cx| add_adjustment(3, cx));
    cx.on_action(|_: &NewVibranceLayer, cx| add_adjustment(4, cx));
    cx.on_action(|_: &NewHueSaturationLayer, cx| add_adjustment(5, cx));
    cx.on_action(|_: &NewBlackAndWhiteLayer, cx| add_adjustment(6, cx));
    cx.on_action(|_: &NewPhotoFilterLayer, cx| add_adjustment(7, cx));
    cx.on_action(|_: &NewChannelMixerLayer, cx| add_adjustment(8, cx));
    cx.on_action(|_: &NewInvertLayer, cx| add_adjustment(9, cx));
    cx.on_action(|_: &NewPosterizeLayer, cx| add_adjustment(10, cx));
    cx.on_action(|_: &NewThresholdLayer, cx| add_adjustment(11, cx));
    cx.on_action(|_: &NewGradientMapLayer, cx| add_adjustment(12, cx));
    cx.on_action(|_: &AdjustmentSettings, cx| cx.defer(show_settings_dialog));
}

pub fn menu_items() -> Vec<gpui::MenuItem> {
    vec![
        gpui::MenuItem::action("New Brightness/Contrast Layer", NewBrightnessContrastLayer),
        gpui::MenuItem::action("New Levels Layer", NewLevelsLayer),
        gpui::MenuItem::action("New Curves Layer", NewCurvesLayer),
        gpui::MenuItem::action("New Exposure Layer", NewExposureLayer),
        gpui::MenuItem::action("New Vibrance Layer", NewVibranceLayer),
        gpui::MenuItem::action("New Hue/Saturation Layer", NewHueSaturationLayer),
        gpui::MenuItem::action("New Black & White Layer", NewBlackAndWhiteLayer),
        gpui::MenuItem::action("New Photo Filter Layer", NewPhotoFilterLayer),
        gpui::MenuItem::action("New Channel Mixer Layer", NewChannelMixerLayer),
        gpui::MenuItem::action("New Invert Layer", NewInvertLayer),
        gpui::MenuItem::action("New Posterize Layer", NewPosterizeLayer),
        gpui::MenuItem::action("New Threshold Layer", NewThresholdLayer),
        gpui::MenuItem::action("New Gradient Map Layer", NewGradientMapLayer),
        gpui::MenuItem::separator(),
        gpui::MenuItem::action("Adjustment Settings…", AdjustmentSettings),
    ]
}

fn add_adjustment(index: usize, cx: &mut App) {
    let Some(document) = cx.global::<DocumentManager>().active() else {
        return;
    };
    let Some(adjustment) = Adjustment::defaults().into_iter().nth(index) else {
        return;
    };
    edit_document(&document, cx, |document| {
        let (parent, above) = match document.active_layer() {
            Some(active) => (document.parent(active).flatten(), Some(active)),
            None => (None, document.root().last().copied()),
        };
        let id = document.next_layer_id();
        let layer = NewLayer::new(adjustment.name().to_string(), NewLayerKind::Adjustment(adjustment));
        if document.submit(OperationKind::AddLayer {
            id,
            parent,
            above,
            layer,
        }) {
            document.set_active_layer(id);
        }
    });
}

fn show_settings_dialog(cx: &mut App) {
    let windows = cx.active_window().into_iter().chain(cx.windows());
    for window in windows.collect::<Vec<_>>() {
        let Some(window) = window.downcast::<Workspace>() else {
            continue;
        };
        if window
            .update(cx, |workspace, window, cx| workspace.show_adjustment_settings(window, cx))
            .is_ok()
        {
            return;
        }
    }
}

fn active_adjustment(document: &Document) -> Option<(LayerId, Adjustment)> {
    let id = document.active_layer()?;
    match document.layer(id)?.kind() {
        LayerKind::Adjustment(adjustment) => Some((id, adjustment.settings().clone())),
        _ => None,
    }
}

struct Field {
    label: &'static str,
    min: i32,
    max: i32,
    value: i32,
}

fn field(label: &'static str, min: i32, max: i32, value: impl Into<i32>) -> Field {
    Field {
        label,
        min,
        max,
        value: value.into(),
    }
}

fn curve_output(points: &[CurvePoint], input: u8) -> i32 {
    points
        .iter()
        .find(|point| point.input == input)
        .map(|point| point.output as i32)
        .unwrap_or(input as i32)
}

fn fields(adjustment: &Adjustment) -> Vec<Field> {
    match adjustment {
        Adjustment::BrightnessContrast(settings) => vec![
            field("Brightness", -150, 150, settings.brightness),
            field("Contrast", -100, 100, settings.contrast),
            field("Legacy", 0, 1, settings.legacy as i32),
        ],
        Adjustment::Levels(levels) => vec![
            field("Input Black", 0, 253, levels.master.input_black),
            field("Input White", 2, 255, levels.master.input_white),
            field("Gamma ×100", 10, 999, levels.master.gamma as i32),
            field("Output Black", 0, 255, levels.master.output_black),
            field("Output White", 0, 255, levels.master.output_white),
        ],
        Adjustment::Curves(curves) => vec![
            field("Out at 64", 0, 255, curve_output(&curves.master, 64)),
            field("Out at 128", 0, 255, curve_output(&curves.master, 128)),
            field("Out at 192", 0, 255, curve_output(&curves.master, 192)),
        ],
        Adjustment::Exposure(exposure) => vec![
            field("Exposure ×100", -2000, 2000, (exposure.exposure * 100.).round() as i32),
            field("Offset ×1000", -500, 500, (exposure.offset * 1000.).round() as i32),
            field("Gamma ×100", 1, 999, (exposure.gamma * 100.).round() as i32),
        ],
        Adjustment::Vibrance(vibrance) => vec![
            field("Vibrance", -100, 100, vibrance.vibrance),
            field("Saturation", -100, 100, vibrance.saturation),
        ],
        Adjustment::HueSaturation(settings) => {
            let shift = if settings.colorize { settings.colorization } else { settings.master };
            vec![
                field("Hue", -180, 360, shift.hue),
                field("Saturation", -100, 100, shift.saturation),
                field("Lightness", -100, 100, shift.lightness),
                field("Colorize", 0, 1, settings.colorize as i32),
            ]
        }
        Adjustment::BlackAndWhite(settings) => vec![
            field("Reds", -200, 300, settings.red),
            field("Yellows", -200, 300, settings.yellow),
            field("Greens", -200, 300, settings.green),
            field("Cyans", -200, 300, settings.cyan),
            field("Blues", -200, 300, settings.blue),
            field("Magentas", -200, 300, settings.magenta),
        ],
        Adjustment::PhotoFilter(filter) => vec![
            field("Red", 0, 255, filter.color[0]),
            field("Green", 0, 255, filter.color[1]),
            field("Blue", 0, 255, filter.color[2]),
            field("Density", 0, 100, filter.density),
            field("Luminosity", 0, 1, filter.preserve_luminosity as i32),
        ],
        Adjustment::ChannelMixer(mixer) => {
            let mut fields = vec![field("Monochrome", 0, 1, mixer.monochrome as i32)];
            let labels = [
                ["R ← R", "R ← G", "R ← B", "R const"],
                ["G ← R", "G ← G", "G ← B", "G const"],
                ["B ← R", "B ← G", "B ← B", "B const"],
            ];
            for (row, labels) in [mixer.red, mixer.green, mixer.blue].iter().zip(labels) {
                for (value, label) in row.iter().zip(labels) {
                    fields.push(field(label, -200, 200, *value));
                }
            }
            fields
        }
        Adjustment::Invert => Vec::new(),
        Adjustment::Posterize(posterize) => vec![field("Levels", 2, 255, posterize.levels)],
        Adjustment::Threshold(threshold) => vec![field("Level", 1, 255, threshold.level)],
        Adjustment::GradientMap(map) => {
            let first = map.stops.first().map(|stop| stop.color).unwrap_or([0; 3]);
            let last = map.stops.last().map(|stop| stop.color).unwrap_or([255; 3]);
            vec![
                field("Start Red", 0, 255, first[0]),
                field("Start Green", 0, 255, first[1]),
                field("Start Blue", 0, 255, first[2]),
                field("End Red", 0, 255, last[0]),
                field("End Green", 0, 255, last[1]),
                field("End Blue", 0, 255, last[2]),
                field("Reversed", 0, 1, map.reversed as i32),
            ]
        }
    }
}

fn with_values(adjustment: &Adjustment, values: &[i32]) -> Adjustment {
    let value = |index: usize| values.get(index).copied().unwrap_or(0);
    let mut adjustment = adjustment.clone();
    match &mut adjustment {
        Adjustment::BrightnessContrast(settings) => {
            settings.brightness = value(0) as i16;
            settings.contrast = value(1) as i16;
            settings.legacy = value(2) != 0;
        }
        Adjustment::Levels(levels) => {
            levels.master.input_black = value(0) as u8;
            levels.master.input_white = value(1) as u8;
            levels.master.gamma = value(2) as u16;
            levels.master.output_black = value(3) as u8;
            levels.master.output_white = value(4) as u8;
        }
        Adjustment::Curves(curves) => {
            curves.master = [(0, 0), (64, value(0)), (128, value(1)), (192, value(2)), (255, 255)]
                .into_iter()
                .map(|(input, output)| CurvePoint {
                    input,
                    output: output as u8,
                })
                .collect();
        }
        Adjustment::Exposure(exposure) => {
            exposure.exposure = value(0) as f32 / 100.;
            exposure.offset = value(1) as f32 / 1000.;
            exposure.gamma = value(2) as f32 / 100.;
        }
        Adjustment::Vibrance(vibrance) => {
            vibrance.vibrance = value(0) as i16;
            vibrance.saturation = value(1) as i16;
        }
        Adjustment::HueSaturation(settings) => {
            settings.colorize = value(3) != 0;
            let shift = if settings.colorize {
                &mut settings.colorization
            } else {
                &mut settings.master
            };
            shift.hue = value(0) as i16;
            shift.saturation = value(1) as i16;
            shift.lightness = value(2) as i16;
        }
        Adjustment::BlackAndWhite(settings) => {
            settings.red = value(0) as i16;
            settings.yellow = value(1) as i16;
            settings.green = value(2) as i16;
            settings.cyan = value(3) as i16;
            settings.blue = value(4) as i16;
            settings.magenta = value(5) as i16;
        }
        Adjustment::PhotoFilter(filter) => {
            filter.color = [value(0) as u8, value(1) as u8, value(2) as u8];
            filter.density = value(3) as u8;
            filter.preserve_luminosity = value(4) != 0;
        }
        Adjustment::ChannelMixer(mixer) => {
            mixer.monochrome = value(0) != 0;
            for (row_index, row) in [&mut mixer.red, &mut mixer.green, &mut mixer.blue].into_iter().enumerate() {
                for (column, entry) in row.iter_mut().enumerate() {
                    *entry = value(1 + row_index * 4 + column) as i16;
                }
            }
        }
        Adjustment::Invert => {}
        Adjustment::Posterize(posterize) => posterize.levels = value(0) as u8,
        Adjustment::Threshold(threshold) => threshold.level = value(0) as u8,
        Adjustment::GradientMap(map) => {
            let start = [value(0) as u8, value(1) as u8, value(2) as u8];
            let end = [value(3) as u8, value(4) as u8, value(5) as u8];
            if let Some(stop) = map.stops.first_mut() {
                stop.color = start;
            }
            if let Some(stop) = map.stops.last_mut() {
                stop.color = end;
            }
            map.reversed = value(6) != 0;
        }
    }
    adjustment
}

struct SettingsDialog {
    layer: LayerId,
    adjustment: Adjustment,
    fields: Vec<(Field, Entity<InputState>)>,
}

pub struct AdjustmentMenu {
    dialog: Option<SettingsDialog>,
}

impl AdjustmentMenu {
    pub fn new() -> Self {
        Self { dialog: None }
    }

    pub fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = cx.global::<DocumentManager>().active() else {
            return;
        };
        let Some((layer, adjustment)) = active_adjustment(document.read(cx)) else {
            return;
        };
        let fields = fields(&adjustment)
            .into_iter()
            .map(|field| {
                let value = field.value.to_string();
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                (field, input)
            })
            .collect();
        self.dialog = Some(SettingsDialog {
            layer,
            adjustment,
            fields,
        });
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(dialog) = self.dialog.take() else {
            return true;
        };
        let values: Vec<i32> = dialog
            .fields
            .iter()
            .map(|(field, input)| {
                input
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<i32>()
                    .unwrap_or(field.value)
                    .clamp(field.min, field.max)
            })
            .collect();
        let adjustment = with_values(&dialog.adjustment, &values);
        if adjustment != dialog.adjustment
            && let Some(document) = cx.global::<DocumentManager>().active()
        {
            edit_document(&document, cx, |document| {
                document.submit(OperationKind::SetLayer {
                    id: dialog.layer,
                    change: LayerChange::Adjustment(adjustment),
                });
            });
        }
        cx.notify();
        true
    }

    fn button(id: &'static str, label: &'static str, primary: bool) -> Button {
        Button::new(id)
            .h(px(28.))
            .px(px(12.))
            .flex()
            .items_center()
            .rounded(radius())
            .border_1()
            .border_color(colors().border)
            .when(primary, |this| this.bg(colors().primary).text_color(colors().primary_foreground))
            .child(label)
    }

    fn row(index: usize, field: &Field, input: &Entity<InputState>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(110.)).child(field.label))
            .child(
                InputBase::new(("adjustment-field", index))
                    .w(px(80.))
                    .h(px(28.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .rounded(radius())
                    .border_1()
                    .border_color(colors().input)
                    .styles(|styles| styles.focused(|style| style.border_color(colors().ring)))
                    .on_mouse_down(MouseButton::Left, {
                        let input = input.clone();
                        move |_, window, cx| input.update(cx, |input, cx| input.focus(window, cx))
                    })
                    .child(Input::new(input)),
            )
            .child(
                div()
                    .text_color(colors().muted_foreground)
                    .child(format!("{}..{}", field.min, field.max)),
            )
    }

    fn dialog(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let dialog = self.dialog.as_ref()?;
        let entity = cx.entity().downgrade();
        let confirm = entity.clone();
        let rows: Vec<_> = dialog
            .fields
            .iter()
            .enumerate()
            .map(|(index, (field, input))| Self::row(index, field, input))
            .collect();
        Some(
            Dialog::new(cx)
                .on_ok(move |_, _, cx| confirm.update(cx, |this, cx| this.confirm(cx)).unwrap_or(true))
                .on_open_change(move |open, _, _, cx| {
                    if !open {
                        entity.update(cx, |this, cx| this.close(cx)).ok();
                    }
                })
                .backdrop(
                    DialogBackdrop::new()
                        .absolute()
                        .inset_0()
                        .bg(gpui::black())
                        .opacity(0.4),
                )
                .popup(
                    DialogPopup::new()
                        .w(px(300.))
                        .p(px(16.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .bg(colors().surface)
                        .border_1()
                        .border_color(colors().border)
                        .rounded(radius())
                        .child(DialogTitle::new().child(dialog.adjustment.name()))
                        .children(rows)
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .child(
                                    Self::button("adjustment-cancel", "Cancel", false)
                                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                                )
                                .child(Self::button("adjustment-apply", "Apply", true).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.confirm(cx);
                                    },
                                ))),
                        ),
                ),
        )
    }
}

impl Render for AdjustmentMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if cfg!(any(target_os = "ios", target_os = "macos", target_os = "windows")) {
            return div().children(self.dialog(cx)).into_any_element();
        }
        let entity = cx.entity().downgrade();
        let trigger = div()
            .id("adjustment-menu-trigger")
            .px(px(6.))
            .rounded(radius())
            .cursor_pointer()
            .hover(|style| style.bg(colors().accent))
            .child("Adjust");
        let mut menu = DropdownMenu::new("adjustment-menu", trigger).anchor(Anchor::BottomLeft);
        for (index, adjustment) in Adjustment::defaults().iter().enumerate() {
            menu = menu.item(format!("New {} Layer", adjustment.name()), move |_, cx| {
                add_adjustment(index, cx)
            });
        }
        let menu = menu.item("Adjustment Settings…", move |window, cx| {
            entity.update(cx, |this, cx| this.show_settings(window, cx)).ok();
        });
        div().child(menu).children(self.dialog(cx)).into_any_element()
    }
}
