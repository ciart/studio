use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, App, AppContext as _, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Render, StatefulInteractiveElement as _, Styled, Window, actions, div, px,
};
use gpui_base::{
    Button, Dialog, DialogBackdrop, DialogPopup, DialogTitle,
    input::{Input, InputBase, InputState},
};
use studio_core::{
    document::Document,
    layer::{
        LayerId, LayerKind,
        blend::BlendMode,
        effects::{Effect, EffectKind, GlowSource, GradientStyle, LayerEffects, StrokePosition},
    },
    operation::{LayerChange, OperationKind},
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
        AddStrokeEffect,
        AddInnerShadowEffect,
        AddInnerGlowEffect,
        AddColorOverlayEffect,
        AddGradientOverlayEffect,
        AddOuterGlowEffect,
        AddDropShadowEffect,
        LayerEffectSettings,
    ]
);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &AddStrokeEffect, cx| add_effect(0, cx));
    cx.on_action(|_: &AddInnerShadowEffect, cx| add_effect(1, cx));
    cx.on_action(|_: &AddInnerGlowEffect, cx| add_effect(2, cx));
    cx.on_action(|_: &AddColorOverlayEffect, cx| add_effect(3, cx));
    cx.on_action(|_: &AddGradientOverlayEffect, cx| add_effect(4, cx));
    cx.on_action(|_: &AddOuterGlowEffect, cx| add_effect(5, cx));
    cx.on_action(|_: &AddDropShadowEffect, cx| add_effect(6, cx));
    cx.on_action(|_: &LayerEffectSettings, cx| cx.defer(show_settings_dialog));
}

pub fn menu_items() -> Vec<gpui::MenuItem> {
    vec![
        gpui::MenuItem::separator(),
        gpui::MenuItem::action("Add Stroke Effect", AddStrokeEffect),
        gpui::MenuItem::action("Add Inner Shadow Effect", AddInnerShadowEffect),
        gpui::MenuItem::action("Add Inner Glow Effect", AddInnerGlowEffect),
        gpui::MenuItem::action("Add Color Overlay Effect", AddColorOverlayEffect),
        gpui::MenuItem::action("Add Gradient Overlay Effect", AddGradientOverlayEffect),
        gpui::MenuItem::action("Add Outer Glow Effect", AddOuterGlowEffect),
        gpui::MenuItem::action("Add Drop Shadow Effect", AddDropShadowEffect),
        gpui::MenuItem::action("Layer Effects…", LayerEffectSettings),
    ]
}

fn effect_target(document: &Document) -> Option<(LayerId, LayerEffects)> {
    let id = document.active_layer()?;
    let layer = document.layer(id)?;
    if matches!(layer.kind(), LayerKind::Adjustment(_)) {
        return None;
    }
    Some((id, layer.effects().cloned().unwrap_or_default()))
}

fn add_effect(index: usize, cx: &mut App) {
    let Some(document) = cx.global::<DocumentManager>().active() else {
        return;
    };
    let Some(kind) = EffectKind::defaults().into_iter().nth(index) else {
        return;
    };
    edit_document(&document, cx, |document| {
        let Some((id, mut effects)) = effect_target(document) else {
            return;
        };
        effects.effects.push(Effect::new(kind));
        document.submit(OperationKind::SetLayer {
            id,
            change: LayerChange::Effects(effects),
        });
    });
}

fn show_settings_dialog(cx: &mut App) {
    let windows = cx.active_window().into_iter().chain(cx.windows());
    for window in windows.collect::<Vec<_>>() {
        let Some(window) = window.downcast::<Workspace>() else {
            continue;
        };
        if window
            .update(cx, |workspace, window, cx| workspace.show_effect_settings(window, cx))
            .is_ok()
        {
            return;
        }
    }
}

struct Field {
    label: String,
    min: i32,
    max: i32,
    value: i32,
}

fn field(label: impl Into<String>, min: i32, max: i32, value: impl Into<i32>) -> Field {
    Field {
        label: label.into(),
        min,
        max,
        value: value.into(),
    }
}

fn color_fields(prefix: &str, color: [u8; 3]) -> Vec<Field> {
    vec![
        field(format!("{prefix} Red"), 0, 255, color[0]),
        field(format!("{prefix} Green"), 0, 255, color[1]),
        field(format!("{prefix} Blue"), 0, 255, color[2]),
    ]
}

fn blend_index(mode: BlendMode) -> i32 {
    BlendMode::ALL.iter().position(|known| *known == mode).unwrap_or(0) as i32
}

fn kind_fields(number: usize, kind: &EffectKind) -> Vec<Field> {
    let name = |label: &str| format!("{number} {label}");
    match kind {
        EffectKind::DropShadow(shadow) | EffectKind::InnerShadow(shadow) => {
            let mut fields = color_fields(&name("Color"), shadow.color);
            fields.extend([
                field(name("Angle"), -360, 360, shadow.angle),
                field(name("Distance"), 0, 30000, shadow.distance as i32),
                field(name(if matches!(kind, EffectKind::DropShadow(_)) { "Spread %" } else { "Choke %" }), 0, 100, shadow.spread),
                field(name("Size"), 0, 250, shadow.size as i32),
            ]);
            if matches!(kind, EffectKind::DropShadow(_)) {
                fields.push(field(name("Knocks Out"), 0, 1, shadow.knocks_out as i32));
            }
            fields
        }
        EffectKind::OuterGlow(glow) | EffectKind::InnerGlow(glow) => {
            let mut fields = color_fields(&name("Color"), glow.color);
            fields.extend([
                field(name(if matches!(kind, EffectKind::OuterGlow(_)) { "Spread %" } else { "Choke %" }), 0, 100, glow.spread),
                field(name("Size"), 0, 250, glow.size as i32),
                field(name("Range %"), 1, 100, glow.range),
            ]);
            if matches!(kind, EffectKind::InnerGlow(_)) {
                fields.push(field(name("From Center"), 0, 1, (glow.source == GlowSource::Center) as i32));
            }
            fields
        }
        EffectKind::ColorOverlay(color) => color_fields(&name("Color"), *color),
        EffectKind::GradientOverlay(fill) => {
            let first = fill.stops.first().map(|stop| stop.color).unwrap_or([0; 3]);
            let last = fill.stops.last().map(|stop| stop.color).unwrap_or([255; 3]);
            let style = match fill.style {
                GradientStyle::Linear => 0,
                GradientStyle::Radial => 1,
                GradientStyle::Angle => 2,
                GradientStyle::Reflected => 3,
                GradientStyle::Diamond => 4,
            };
            let mut fields = color_fields(&name("Start"), first);
            fields.extend(color_fields(&name("End"), last));
            fields.extend([
                field(name("Style 0..4"), 0, 4, style),
                field(name("Angle"), -360, 360, fill.angle),
                field(name("Scale %"), 10, 1000, fill.scale as i32),
                field(name("Reversed"), 0, 1, fill.reversed as i32),
            ]);
            fields
        }
        EffectKind::Stroke(stroke) => {
            let position = match stroke.position {
                StrokePosition::Outside => 0,
                StrokePosition::Inside => 1,
                StrokePosition::Center => 2,
            };
            let mut fields = color_fields(&name("Color"), stroke.color);
            fields.extend([
                field(name("Size"), 1, 250, stroke.size as i32),
                field(name("Out/In/Center"), 0, 2, position),
            ]);
            fields
        }
    }
}

fn fields(effects: &LayerEffects) -> Vec<Field> {
    let mut fields = vec![
        field("All Effects On", 0, 1, effects.enabled as i32),
        field("Fill Opacity", 0, 255, effects.fill_opacity),
    ];
    for (index, effect) in effects.effects.iter().enumerate() {
        let number = index + 1;
        fields.extend([
            field(format!("{number} {} On", effect.kind.name()), 0, 1, effect.enabled as i32),
            field(format!("{number} Remove"), 0, 1, 0),
            field(format!("{number} Blend 0..26"), 0, 26, blend_index(effect.blend_mode)),
            field(format!("{number} Opacity"), 0, 255, effect.opacity),
        ]);
        fields.extend(kind_fields(number, &effect.kind));
    }
    fields
}

fn with_values(effects: &LayerEffects, values: &[i32]) -> LayerEffects {
    let mut cursor = 0;
    let mut next = || {
        let value = values.get(cursor).copied().unwrap_or(0);
        cursor += 1;
        value
    };
    let mut result = LayerEffects {
        enabled: next() != 0,
        fill_opacity: next() as u8,
        effects: Vec::new(),
    };
    for effect in &effects.effects {
        let mut effect = effect.clone();
        effect.enabled = next() != 0;
        let remove = next() != 0;
        effect.blend_mode = BlendMode::ALL[next().clamp(0, 26) as usize];
        effect.opacity = next() as u8;
        let color = |next: &mut dyn FnMut() -> i32| [next() as u8, next() as u8, next() as u8];
        let is_drop = matches!(effect.kind, EffectKind::DropShadow(_));
        let is_inner_glow = matches!(effect.kind, EffectKind::InnerGlow(_));
        match &mut effect.kind {
            EffectKind::DropShadow(shadow) | EffectKind::InnerShadow(shadow) => {
                shadow.color = color(&mut next);
                shadow.angle = next() as i16;
                shadow.distance = next() as u16;
                shadow.spread = next() as u8;
                shadow.size = next() as u16;
                if is_drop {
                    shadow.knocks_out = next() != 0;
                }
            }
            EffectKind::OuterGlow(glow) | EffectKind::InnerGlow(glow) => {
                glow.color = color(&mut next);
                glow.spread = next() as u8;
                glow.size = next() as u16;
                glow.range = next() as u8;
                if is_inner_glow {
                    glow.source = if next() != 0 { GlowSource::Center } else { GlowSource::Edge };
                }
            }
            EffectKind::ColorOverlay(value) => *value = color(&mut next),
            EffectKind::GradientOverlay(fill) => {
                let start = color(&mut next);
                let end = color(&mut next);
                if let Some(stop) = fill.stops.first_mut() {
                    stop.color = start;
                }
                if let Some(stop) = fill.stops.last_mut() {
                    stop.color = end;
                }
                fill.style = match next() {
                    1 => GradientStyle::Radial,
                    2 => GradientStyle::Angle,
                    3 => GradientStyle::Reflected,
                    4 => GradientStyle::Diamond,
                    _ => GradientStyle::Linear,
                };
                fill.angle = next() as i16;
                fill.scale = next() as u16;
                fill.reversed = next() != 0;
            }
            EffectKind::Stroke(stroke) => {
                stroke.color = color(&mut next);
                stroke.size = next() as u16;
                stroke.position = match next() {
                    1 => StrokePosition::Inside,
                    2 => StrokePosition::Center,
                    _ => StrokePosition::Outside,
                };
            }
        }
        if !remove {
            result.effects.push(effect);
        }
    }
    result
}

struct SettingsDialog {
    layer: LayerId,
    effects: LayerEffects,
    fields: Vec<(Field, Entity<InputState>)>,
}

pub struct EffectMenu {
    dialog: Option<SettingsDialog>,
}

impl EffectMenu {
    pub fn new() -> Self {
        Self { dialog: None }
    }

    pub fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = cx.global::<DocumentManager>().active() else {
            return;
        };
        let Some((layer, effects)) = effect_target(document.read(cx)) else {
            return;
        };
        let fields = fields(&effects)
            .into_iter()
            .map(|field| {
                let value = field.value.to_string();
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                (field, input)
            })
            .collect();
        self.dialog = Some(SettingsDialog { layer, effects, fields });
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
        let effects = with_values(&dialog.effects, &values);
        if effects != dialog.effects
            && let Some(document) = cx.global::<DocumentManager>().active()
        {
            edit_document(&document, cx, |document| {
                document.submit(OperationKind::SetLayer {
                    id: dialog.layer,
                    change: LayerChange::Effects(effects),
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
            .child(div().w(px(170.)).child(field.label.clone()))
            .child(
                InputBase::new(("effect-field", index))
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
                        .w(px(380.))
                        .p(px(16.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .bg(colors().surface)
                        .border_1()
                        .border_color(colors().border)
                        .rounded(radius())
                        .child(DialogTitle::new().child("Layer Effects"))
                        .child(
                            div()
                                .id("effect-fields")
                                .max_h(px(480.))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .children(rows),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .child(
                                    Self::button("effect-cancel", "Cancel", false)
                                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                                )
                                .child(Self::button("effect-apply", "Apply", true).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.confirm(cx);
                                    },
                                ))),
                        ),
                ),
        )
    }
}

impl Render for EffectMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if cfg!(any(target_os = "ios", target_os = "macos", target_os = "windows")) {
            return div().children(self.dialog(cx)).into_any_element();
        }
        let entity = cx.entity().downgrade();
        let trigger = div()
            .id("effect-menu-trigger")
            .px(px(6.))
            .rounded(radius())
            .cursor_pointer()
            .hover(|style| style.bg(colors().accent))
            .child("Effects");
        let mut menu = DropdownMenu::new("effect-menu", trigger).anchor(Anchor::BottomLeft);
        for (index, kind) in EffectKind::defaults().iter().enumerate() {
            menu = menu.item(format!("Add {} Effect", kind.name()), move |_, cx| add_effect(index, cx));
        }
        let menu = menu.item("Layer Effects…", move |window, cx| {
            entity.update(cx, |this, cx| this.show_settings(window, cx)).ok();
        });
        div().child(menu).children(self.dialog(cx)).into_any_element()
    }
}
