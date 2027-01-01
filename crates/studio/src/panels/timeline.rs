use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU32,
    sync::Arc,
    time::Duration,
};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, DragMoveEvent, Entity, Focusable as _, ImageFrame,
    ImageSource, InteractiveElement, IntoElement, MouseButton, ObjectFit, ParentElement, Render,
    RenderImage, SharedString, StatefulInteractiveElement, Styled, StyledImage, Subscription,
    Window, div, img, px, relative, white,
};
use gpui_base::{
    Button, Popup, Select, Slider, SliderIndicator, SliderThumb, SliderTrack, Switch, SwitchThumb,
    SwitchTrack,
    input::{Input, InputBase, InputEvent, InputState},
    slider::{SliderEvent, SliderState},
};
use studio_core::{
    document::{Document, DocumentEvent},
    layer::{
        Layer, LayerId, LayerKind,
        blend::BlendMode,
        raster::{CelThumbnail, Raster},
    },
    operation::{LayerChange, NewLayer, NewLayerKind, OperationKind},
    pixel::Bgra8,
};

use studio_shell::{
    theme::{colors, radius},
    widgets::{empty_hint, icon},
};

use crate::documents::{DocumentChanged, DocumentManager, edit_document};

const ROW_TOP: f32 = 30.;
const ROW_STEP: f32 = 31.;
const INDENT: f32 = 12.;

pub struct TimelinePanel {
    document: Option<Entity<Document>>,
    _manager: Subscription,
    _document: Vec<Subscription>,
    drop_target: Option<(LayerId, DropPlace)>,
    dragging: Option<LayerId>,
    thumbnails: HashMap<*const CelThumbnail, (Arc<CelThumbnail>, Option<Arc<RenderImage>>)>,
    name: Option<(Entity<InputState>, Subscription)>,
    named: Option<(LayerId, SharedString)>,
    opacity: Entity<SliderState>,
    _opacity: Subscription,
    blend_open: bool,
    collapsed: HashMap<gpui::EntityId, HashSet<LayerId>>,
}

struct ActiveLayer {
    id: LayerId,
    name: SharedString,
    opacity: u8,
    blend_mode: BlendMode,
    is_clipped: bool,
    pass_through: Option<bool>,
    merge_below: Option<LayerId>,
    can_merge_group: bool,
    mask: Option<MaskState>,
    is_raster: bool,
}

#[derive(Clone, Copy)]
struct MaskState {
    is_enabled: bool,
    is_editing: bool,
}

struct Row {
    id: LayerId,
    depth: usize,
    name: SharedString,
    is_visible: bool,
    is_locked: bool,
    is_group: bool,
    cels: Vec<(u32, u32)>,
    mask: Option<MaskState>,
    is_collapsed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DropPlace {
    Above,
    Below,
    Into,
}

struct LayerDrag(LayerId);

struct LayerDragPreview {
    name: SharedString,
    depth: usize,
    is_visible: bool,
    is_locked: bool,
}

impl Render for LayerDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        row_frame()
            .bg(colors().accent)
            .rounded(px(4.))
            .child(eye_icon(self.is_visible))
            .child(lock_icon(self.is_locked))
            .child(row_name(self.name.clone(), self.depth))
    }
}

fn row_frame() -> gpui::Div {
    div()
        .w(px(160.))
        .h(px(30.))
        .flex()
        .items_center()
        .p(px(4.))
        .overflow_hidden()
}

fn eye_icon(is_visible: bool) -> impl IntoElement {
    if is_visible {
        icon("icons/eye.svg", 20., 20., white())
    } else {
        icon("icons/eye_off.svg", 20., 20., white().alpha(0.4))
    }
}

fn lock_icon(is_locked: bool) -> impl IntoElement {
    if is_locked {
        icon("icons/lock.svg", 20., 20., white())
    } else {
        icon("icons/unlock.svg", 20., 20., white().alpha(0.4))
    }
}

fn row_name(name: SharedString, depth: usize) -> impl IntoElement {
    div()
        .ml(px(8. + INDENT * depth as f32))
        .text_size(px(12.))
        .text_color(white())
        .whitespace_nowrap()
        .child(name)
}

fn drag_layout(
    rows: &[Row],
    dragging: Option<LayerId>,
    target: Option<(LayerId, DropPlace)>,
) -> (Vec<Option<usize>>, Option<usize>) {
    let Some(start) = dragging.and_then(|id| rows.iter().position(|row| row.id == id)) else {
        return ((0..rows.len()).map(Some).collect(), None);
    };
    let depth = rows[start].depth;
    let end = start
        + 1
        + rows[start + 1..]
            .iter()
            .take_while(|row| row.depth > depth)
            .count();
    let collapsed = |index: usize| match index {
        index if index < start => Some(index),
        index if index >= end => Some(index - (end - start)),
        _ => None,
    };
    let slot = target
        .and_then(|(id, place)| {
            let index = collapsed(rows.iter().position(|row| row.id == id)?)?;
            Some(if place == DropPlace::Above { index } else { index + 1 })
        })
        .unwrap_or(start);
    let display = (0..rows.len())
        .map(|index| collapsed(index).map(|index| if index < slot { index } else { index + 1 }))
        .collect();
    (display, Some(slot))
}

impl TimelinePanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let opacity = cx.new(|_| SliderState::new().min(0.).max(100.).step(1.));
        let _opacity = cx.subscribe(&opacity, |this, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
            let released = matches!(event, SliderEvent::Release(_));
            let opacity = (value.end().clamp(0., 100.) * 2.55).round() as u8;
            this.edit(cx, |document| {
                if let Some(id) = document.active_layer()
                    && document
                        .layer(id)
                        .is_some_and(|layer| layer.opacity() != opacity)
                {
                    document.submit(OperationKind::SetLayer {
                        id,
                        change: LayerChange::Opacity(opacity),
                    });
                }
                if released {
                    document.seal();
                }
            });
        });
        let mut this = Self {
            document: None,
            _manager: cx.observe_global::<DocumentManager>(|this, cx| this.follow_active(cx)),
            _document: Vec::new(),
            drop_target: None,
            dragging: None,
            thumbnails: HashMap::new(),
            name: None,
            named: None,
            opacity,
            _opacity,
            blend_open: false,
            collapsed: HashMap::new(),
        };
        this.follow_active(cx);
        this
    }

    fn follow_active(&mut self, cx: &mut Context<Self>) {
        let active = cx.global::<DocumentManager>().active();
        if active == self.document {
            return;
        }
        self._document = active
            .as_ref()
            .map(|document| {
                vec![
                    cx.observe(document, |_, _, cx| cx.notify()),
                    cx.subscribe(document, |_, _, event: &DocumentChanged, cx| {
                        if matches!(
                            event.0,
                            DocumentEvent::CelChanged { .. } | DocumentEvent::LayersChanged
                        ) {
                            cx.notify();
                        }
                    }),
                ]
            })
            .unwrap_or_default();
        self.document = active;
        cx.notify();
    }

    fn update_thumbnails(
        &mut self,
        ids: &[LayerId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> HashMap<(LayerId, u32), Arc<RenderImage>> {
        let mut images = HashMap::new();
        if let Some(document) = &self.document {
            let document = document.read(cx);
            for id in ids {
                let Some(LayerKind::Raster(raster)) = document.layer(*id).map(Layer::kind) else {
                    continue;
                };
                let mut start = 0u32;
                let thumbnails: Vec<_> = studio_core::with_raster!(raster, raster => raster
                    .spans()
                    .iter()
                    .map(|span| (span.length(), span.cel().and_then(|cel| cel.thumbnail(document.size()))))
                    .collect());
                for (length, thumbnail) in thumbnails {
                    if let Some(thumbnail) = thumbnail {
                        let entry = self
                            .thumbnails
                            .entry(Arc::as_ptr(&thumbnail))
                            .or_insert_with(|| {
                                let image = render_image(&thumbnail);
                                (thumbnail, image)
                            });
                        if let Some(image) = &entry.1 {
                            images.insert((*id, start), image.clone());
                        }
                    }
                    start = start.saturating_add(length.get());
                }
            }
        }
        self.thumbnails.retain(|_, (thumbnail, image)| {
            let is_used = Arc::strong_count(thumbnail) > 1;
            if !is_used && let Some(image) = image.take() {
                cx.drop_image(image, Some(window));
            }
            is_used
        });
        images
    }

    fn edit(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Document)) {
        let Some(document) = &self.document else {
            return;
        };
        edit_document(document, cx, edit);
    }

    fn active_layer(&self, cx: &Context<Self>) -> Option<ActiveLayer> {
        let document = self.document.as_ref()?.read(cx);
        let id = document.active_layer()?;
        let layer = document.layer(id)?;
        Some(ActiveLayer {
            id,
            name: layer.name().to_string().into(),
            opacity: layer.opacity(),
            blend_mode: layer.blend_mode(),
            is_clipped: layer.is_clipped(),
            pass_through: match layer.kind() {
                LayerKind::Group(group) => Some(group.is_pass_through()),
                _ => None,
            },
            merge_below: document.merge_down_target(id),
            can_merge_group: document.can_merge_group(id),
            mask: layer.mask().map(|mask| MaskState {
                is_enabled: mask.is_enabled(),
                is_editing: document.is_editing_mask(),
            }),
            is_raster: matches!(layer.kind(), LayerKind::Raster(_)),
        })
    }

    fn name_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = &self.name {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(&input, window, |this, input, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.commit_name(input, window, cx);
            }
        });
        self.name = Some((input.clone(), subscription));
        input
    }

    fn commit_name(
        &mut self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((id, current)) = self.named.clone() else {
            return;
        };
        let value = input.read(cx).value();
        let name = value.trim();
        if name.is_empty() || name == current.as_ref() {
            if value != current {
                input.update(cx, |input, cx| {
                    input.set_value(current.to_string(), window, cx)
                });
            }
            return;
        }
        let name = name.to_string();
        self.named = Some((id, name.clone().into()));
        self.edit(cx, |document| {
            document.submit(OperationKind::SetLayer {
                id,
                change: LayerChange::Name(name),
            });
        });
    }

    fn sync_settings(
        &mut self,
        layer: Option<&ActiveLayer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let input = self.name_input(window, cx);
        let Some(layer) = layer else {
            return input;
        };
        let key = (layer.id, layer.name.clone());
        if self.named.as_ref() != Some(&key) && !input.read(cx).focus_handle(cx).is_focused(window)
        {
            input.update(cx, |input, cx| {
                input.set_value(layer.name.to_string(), window, cx)
            });
            self.named = Some(key);
        }
        let percent = (layer.opacity as f32 / 2.55).round();
        if self.opacity.read(cx).value().end() != percent {
            self.opacity
                .update(cx, |slider, cx| slider.set_value(percent, window, cx));
        }
        input
    }

    fn set_blend_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.blend_open != open {
            self.blend_open = open;
            cx.notify();
        }
    }

    fn settings(
        &mut self,
        layer: Option<ActiveLayer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let input = self.sync_settings(layer.as_ref(), window, cx);
        let strip = div()
            .h(px(36.))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(8.))
            .bg(colors().secondary)
            .border_b_1()
            .border_color(colors().surface);
        let Some(layer) = layer else {
            return strip
                .child(empty_hint("No layer selected"))
                .into_any_element();
        };
        let id = layer.id;
        let entity = cx.entity().downgrade();
        let percent = self.opacity.read(cx).percentage().end;
        let opacity = &self.opacity;

        let name = InputBase::new("layer-name")
            .w(px(120.))
            .h(px(24.))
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
            .child(Input::new(&input));

        let slider = Slider::new(opacity)
            .w(px(100.))
            .h(px(24.))
            .accessibility_label("Opacity")
            .child(
                SliderTrack::new(opacity)
                    .relative()
                    .w_full()
                    .h_full()
                    .child(
                        div()
                            .absolute()
                            .top(px(11.))
                            .left_0()
                            .w_full()
                            .h(px(2.))
                            .bg(colors().input),
                    )
                    .child(
                        SliderIndicator::new(opacity)
                            .absolute()
                            .top(px(11.))
                            .left_0()
                            .w_full()
                            .h(px(2.))
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left_0()
                                    .right(relative(1. - percent))
                                    .bg(colors().primary),
                            ),
                    )
                    .child(
                        SliderThumb::new(opacity)
                            .absolute()
                            .top(px(5.))
                            .left(relative(percent))
                            .ml(px(-7.))
                            .size(px(14.))
                            .rounded_full()
                            .bg(colors().foreground),
                    ),
            );

        let open = self.blend_open;
        let trigger = div()
            .id("layer-blend-trigger")
            .w(px(120.))
            .h(px(24.))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(radius())
            .border_1()
            .border_color(colors().input)
            .child(SharedString::from(format!("{:?}", layer.blend_mode)))
            .on_click(cx.listener(move |this, _, _, cx| this.set_blend_open(!open, cx)));
        let options = div()
            .id("layer-blend-options")
            .max_h(px(320.))
            .overflow_y_scroll()
            .p(px(4.))
            .bg(colors().surface)
            .border_1()
            .border_color(colors().border)
            .rounded(radius())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.set_blend_open(false, cx)))
            .children(BlendMode::ALL.into_iter().enumerate().map(|(index, mode)| {
                div()
                    .id(("layer-blend-mode", index))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(radius())
                    .text_color(if mode.is_composited() {
                        colors().foreground
                    } else {
                        colors().muted_foreground
                    })
                    .when(mode == layer.blend_mode, |this| this.bg(colors().accent))
                    .hover(|style| style.bg(colors().accent))
                    .child(SharedString::from(format!("{mode:?}")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.blend_open = false;
                        this.edit(cx, |document| {
                            document.submit(OperationKind::SetLayer {
                                id,
                                change: LayerChange::Blend(mode),
                            });
                        });
                        cx.notify();
                    }))
            }));
        let blend = Popup::new(
            "layer-blend-popup",
            Select::new("layer-blend")
                .open(open)
                .accessibility_label("Blend mode")
                .on_open_change({
                    let entity = entity.clone();
                    move |next, _, cx| {
                        entity
                            .update(cx, |this, cx| this.set_blend_open(next, cx))
                            .ok();
                    }
                })
                .child(trigger),
        )
        .when(open, |this| this.content(options));

        strip
            .child(name)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child("Opacity")
                    .child(slider)
                    .child(SharedString::from(format!(
                        "{}%",
                        (layer.opacity as f32 / 2.55).round() as u32
                    ))),
            )
            .child(blend)
            .child(toggle(
                "layer-clip",
                "Clip",
                layer.is_clipped,
                cx.listener(move |this, checked: &bool, _, cx| {
                    let checked = *checked;
                    this.edit(cx, |document| {
                        document.submit(OperationKind::SetLayer {
                            id,
                            change: LayerChange::Clipped(checked),
                        });
                    });
                }),
            ))
            .when_some(layer.pass_through, |this, pass_through| {
                this.child(toggle(
                    "layer-pass-through",
                    "Pass-through",
                    pass_through,
                    cx.listener(move |this, checked: &bool, _, cx| {
                        let checked = *checked;
                        this.edit(cx, |document| {
                            document.submit(OperationKind::SetLayer {
                                id,
                                change: LayerChange::PassThrough(checked),
                            });
                        });
                    }),
                ))
            })
            .child(
                Button::new("layer-delete")
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(radius())
                    .border_1()
                    .border_color(colors().input)
                    .hover(|style| style.bg(colors().accent))
                    .child("Delete")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit(cx, |document| {
                            document.submit(OperationKind::RemoveLayer { id });
                        });
                    })),
            )
            .child(strip_button("layer-duplicate", "Duplicate", true).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.edit(cx, |document| {
                        let Some(name) = document.layer(id).map(|layer| format!("{} copy", layer.name()))
                        else {
                            return;
                        };
                        let copy = document.next_layer_id();
                        if document.submit(OperationKind::DuplicateLayer {
                            source: id,
                            id: copy,
                            name,
                        }) {
                            document.set_active_layer(copy);
                        }
                    });
                },
            )))
            .child(
                strip_button("layer-merge-down", "Merge Down", layer.merge_below.is_some()).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.edit(cx, |document| {
                            if let Some(below) = document.merge_down_target(id) {
                                document.submit(OperationKind::MergeDown { layer: id, below });
                            }
                        });
                    }),
                ),
            )
            .child(
                strip_button("layer-merge-group", "Merge Group", layer.can_merge_group).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.edit(cx, |document| {
                            let merged = document.next_layer_id();
                            let layers = document.visible_layers(id);
                            if document.submit(OperationKind::MergeGroup {
                                group: id,
                                id: merged,
                                layers,
                            }) {
                                document.set_active_layer(merged);
                            }
                        });
                    }),
                ),
            )
            .into_any_element()
    }

    fn collapsed_layers(&self) -> HashSet<LayerId> {
        self.document
            .as_ref()
            .and_then(|document| self.collapsed.get(&document.entity_id()))
            .cloned()
            .unwrap_or_default()
    }

    fn toggle_collapsed(&mut self, id: LayerId, cx: &mut Context<Self>) {
        let Some(document) = &self.document else {
            return;
        };
        let collapsed = self.collapsed.entry(document.entity_id()).or_default();
        if !collapsed.remove(&id) {
            collapsed.insert(id);
        }
        cx.notify();
    }

    fn frame_strip(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let strip = div()
            .id("timeline-frame-strip")
            .min_h(px(36.))
            .w_full()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .py(px(6.))
            .bg(colors().secondary)
            .border_b_1()
            .border_color(colors().surface);
        let Some(document) = &self.document else {
            return strip.into_any_element();
        };
        let document = document.read(cx);
        let frame = document.current_frame();
        let frame_count = document.frame_count();
        let active = document.active_layer();
        let cel = active.filter(|layer| document.cel_editable(*layer, frame)).map(|layer| {
            let span = document.cel_span(layer, frame).filter(|(_, _, has_cel)| *has_cel);
            let limit = document.cel_length_limit(layer, frame).unwrap_or(0);
            (layer, span.map(|(start, length, _)| (start, length.get(), limit)))
        });
        let can_new_cel = matches!(cel, Some((_, None)));
        let span = cel.and_then(|(layer, span)| Some((layer, span?)));
        let can_lengthen = span.is_some_and(|(_, (start, length, limit))| frame >= start && length < limit);
        let can_shorten = span.is_some_and(|(_, (_, length, _))| length > 1);

        strip
            .child(strip_button("timeline-add-frame", "Add Frame", true).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.edit(cx, |document| {
                        if document.submit(OperationKind::InsertFrame { at: frame + 1 }) {
                            document.set_current_frame(frame + 1);
                        }
                    });
                },
            )))
            .child(
                strip_button("timeline-delete-frame", "Delete Frame", frame_count > 1).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.edit(cx, |document| {
                            document.submit(OperationKind::RemoveFrame { at: frame });
                        });
                    }),
                ),
            )
            .child(strip_button("timeline-new-cel", "New Cel", can_new_cel).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.edit(cx, |document| {
                        if let Some(layer) = document.active_layer() {
                            document.submit(OperationKind::NewCel { layer, frame });
                        }
                    });
                },
            )))
            .child(
                strip_button("timeline-delete-cel", "Delete Cel", span.is_some()).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.edit(cx, |document| {
                            if let Some(layer) = document.active_layer() {
                                document.submit(OperationKind::DeleteCel { layer, frame });
                            }
                        });
                    }),
                ),
            )
            .child(
                strip_button("timeline-lengthen-cel", "Lengthen", can_lengthen).on_click(
                    cx.listener(move |this, _, _, cx| this.change_cel_length(frame, 1, cx)),
                ),
            )
            .child(
                strip_button("timeline-shorten-cel", "Shorten", can_shorten).on_click(
                    cx.listener(move |this, _, _, cx| this.change_cel_length(frame, -1, cx)),
                ),
            )
            .child(strip_button("timeline-new-group", "New Group", true).on_click(cx.listener(
                |this, _, _, cx| this.add_group(cx),
            )))
            .children(self.mask_controls(cx))
            .into_any_element()
    }

    fn mask_controls(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(layer) = self.active_layer(cx) else {
            return Vec::new();
        };
        let id = layer.id;
        let Some(mask) = layer.mask else {
            return vec![strip_button("layer-add-mask", "Add Mask", true)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit(cx, |document| {
                        if document.submit(OperationKind::AddMask { layer: id }) {
                            document.set_editing_mask(true);
                        }
                    });
                }))
                .into_any_element()];
        };
        vec![
            toggle(
                "layer-edit-mask",
                "Edit Mask",
                mask.is_editing,
                cx.listener(move |this, checked: &bool, _, cx| {
                    let checked = *checked;
                    this.edit(cx, |document| {
                        document.set_editing_mask(checked);
                    });
                }),
            )
            .into_any_element(),
            toggle(
                "layer-mask-enabled",
                "Mask On",
                mask.is_enabled,
                cx.listener(move |this, checked: &bool, _, cx| {
                    let checked = *checked;
                    this.edit(cx, |document| {
                        document.submit(OperationKind::SetLayer {
                            id,
                            change: LayerChange::MaskEnabled(checked),
                        });
                    });
                }),
            )
            .into_any_element(),
            strip_button("layer-apply-mask", "Apply Mask", layer.is_raster && mask.is_enabled)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit(cx, |document| {
                        document.submit(OperationKind::ApplyMask { layer: id });
                    });
                }))
                .into_any_element(),
            strip_button("layer-delete-mask", "Delete Mask", true)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit(cx, |document| {
                        document.submit(OperationKind::RemoveMask { layer: id });
                    });
                }))
                .into_any_element(),
        ]
    }

    fn change_cel_length(&mut self, frame: u32, delta: i32, cx: &mut Context<Self>) {
        self.edit(cx, |document| {
            let Some(layer) = document.active_layer() else {
                return;
            };
            let Some((_, length, true)) = document.cel_span(layer, frame) else {
                return;
            };
            let Some(length) = length.get().checked_add_signed(delta).and_then(NonZeroU32::new) else {
                return;
            };
            document.submit(OperationKind::SetCelLength { layer, frame, length });
        });
    }

    fn add_group(&mut self, cx: &mut Context<Self>) {
        self.edit(cx, |document| {
            let count = rows(document).len();
            let (parent, above) = match document.active_layer() {
                Some(active) => (document.parent(active).flatten(), Some(active)),
                None => (None, document.root().last().copied()),
            };
            let id = document.next_layer_id();
            let layer = NewLayer::new(format!("Group {}", count + 1), NewLayerKind::Group);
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

    fn add_layer(&mut self, cx: &mut Context<Self>) {
        self.edit(cx, |document| {
            let count = rows(document).len();
            let (parent, above) = match document.active_layer() {
                Some(active) => (document.parent(active).flatten(), Some(active)),
                None => (None, document.root().last().copied()),
            };
            let length = NonZeroU32::new(document.frame_count()).unwrap_or(NonZeroU32::MIN);
            let mut layer = NewLayer::new(
                format!("Layer {}", count + 1),
                NewLayerKind::Raster { length },
            );
            layer.is_clipped = above.is_some_and(|above| joins_clipping(document, parent, above));
            let id = document.next_layer_id();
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

    fn accepts_drop(&self, dragged: LayerId, target: LayerId, place: DropPlace, cx: &Context<Self>) -> bool {
        let Some(document) = &self.document else {
            return false;
        };
        let document = document.read(cx);
        if document.is_self_or_descendant(target, dragged) {
            return false;
        }
        match destination(document, target, place) {
            Some((Some(parent), _)) => !document.is_self_or_descendant(parent, dragged),
            Some((None, _)) => true,
            None => false,
        }
    }

    fn track_drop(&mut self, event: &DragMoveEvent<LayerDrag>, cx: &mut Context<Self>) {
        let position = event.event.position;
        if !event.bounds.contains(&position) {
            return;
        }
        let Some(document) = &self.document else {
            return;
        };
        let rows = visible_rows(document.read(cx), &self.collapsed_layers());
        let dragged = event.drag(cx).0;
        let y = f32::from(position.y - event.bounds.origin.y) - ROW_TOP;
        if y < 0. {
            return;
        }
        let slot = (y / ROW_STEP).floor();
        let offset = y - slot * ROW_STEP;
        if offset >= ROW_STEP - 1. {
            return;
        }
        let (display, _) = drag_layout(&rows, Some(dragged), self.drop_target);
        let Some(index) = display
            .iter()
            .position(|display| *display == Some(slot as usize))
        else {
            return;
        };
        let row = &rows[index];
        let place = if offset < (ROW_STEP - 1.) / 2. {
            DropPlace::Above
        } else if row.is_group {
            DropPlace::Into
        } else {
            DropPlace::Below
        };
        let next = Some((row.id, place))
            .filter(|(target, place)| self.accepts_drop(dragged, *target, *place, cx));
        if next != self.drop_target {
            self.drop_target = next;
            cx.notify();
        }
    }

    fn start_drag(&mut self, id: LayerId, cx: &mut Context<Self>) {
        self.dragging = Some(id);
        self.drop_target = None;
        cx.notify();
    }

    fn drop_layer(&mut self, id: LayerId, cx: &mut Context<Self>) {
        self.dragging = None;
        let Some((target, place)) = self.drop_target.take() else {
            return;
        };
        cx.notify();
        let Some(document) = self.document.clone() else {
            return;
        };
        edit_document(&document, cx, |document| {
            if document.is_self_or_descendant(target, id) {
                return;
            }
            let Some((parent, mut index)) = destination(document, target, place) else {
                return;
            };
            let Some(old_parent) = document.parent(id) else {
                return;
            };
            let Some(old_index) = document
                .children(old_parent)
                .and_then(|children| children.iter().position(|child| *child == id))
            else {
                return;
            };
            if old_parent == parent && old_index < index {
                index -= 1;
            }
            if old_parent == parent && old_index == index {
                return;
            }
            let above = document.children(parent).and_then(|children| {
                let mut siblings = children.iter().filter(|child| **child != id);
                index.checked_sub(1).and_then(|before| siblings.nth(before)).copied()
            });
            if document.submit(OperationKind::MoveLayer { id, parent, above }) {
                document.set_active_layer(id);
            }
        });
    }
}

fn destination(
    document: &Document,
    target: LayerId,
    place: DropPlace,
) -> Option<(Option<LayerId>, usize)> {
    if place == DropPlace::Into {
        return Some((Some(target), document.children(Some(target))?.len()));
    }
    let parent = document.parent(target)?;
    let index = document
        .children(parent)?
        .iter()
        .position(|child| *child == target)?;
    match place {
        DropPlace::Above => Some((parent, index + 1)),
        _ => Some((parent, index)),
    }
}

fn rows(document: &Document) -> Vec<Row> {
    visible_rows(document, &HashSet::new())
}

fn visible_rows(document: &Document, collapsed: &HashSet<LayerId>) -> Vec<Row> {
    let mut rows = Vec::new();
    collect_rows(document, document.root(), 0, collapsed, &mut rows);
    rows
}

fn collect_rows(
    document: &Document,
    ids: &[LayerId],
    depth: usize,
    collapsed: &HashSet<LayerId>,
    rows: &mut Vec<Row>,
) {
    for id in ids.iter().rev() {
        let Some(layer) = document.layer(*id) else {
            continue;
        };
        rows.push(Row {
            id: *id,
            depth,
            name: layer.name().to_string().into(),
            is_visible: layer.is_visible(),
            is_locked: layer.is_locked(),
            is_group: matches!(layer.kind(), LayerKind::Group(_)),
            cels: match layer.kind() {
                LayerKind::Raster(raster) => studio_core::with_raster!(raster, raster => cel_spans(raster)),
                _ => Vec::new(),
            },
            mask: layer.mask().map(|mask| MaskState {
                is_enabled: mask.is_enabled(),
                is_editing: document.active_layer() == Some(*id) && document.is_editing_mask(),
            }),
            is_collapsed: collapsed.contains(id),
        });
        if let LayerKind::Group(group) = layer.kind()
            && !collapsed.contains(id)
        {
            collect_rows(document, group.children(), depth + 1, collapsed, rows);
        }
    }
}

fn cel_spans<P>(raster: &Raster<P>) -> Vec<(u32, u32)> {
    let mut cels = Vec::new();
    let mut start = 0u32;
    for span in raster.spans() {
        let length = span.length().get();
        if span.cel().is_some() {
            cels.push((start, length));
        }
        start = start.saturating_add(length);
    }
    cels
}

fn strip_button(id: &'static str, label: &'static str, is_enabled: bool) -> Button {
    Button::new(id)
        .h(px(24.))
        .px(px(8.))
        .flex()
        .items_center()
        .rounded(radius())
        .border_1()
        .border_color(colors().input)
        .disabled(!is_enabled)
        .when(is_enabled, |this| this.hover(|style| style.bg(colors().accent)))
        .when(!is_enabled, |this| this.text_color(colors().muted_foreground))
        .child(label)
}

fn joins_clipping(document: &Document, parent: Option<LayerId>, above: LayerId) -> bool {
    let Some(siblings) = document.children(parent) else {
        return false;
    };
    siblings
        .iter()
        .position(|id| *id == above)
        .and_then(|position| siblings.get(position + 1))
        .and_then(|id| document.layer(*id))
        .is_some_and(|layer| layer.is_clipped())
}

fn toggle(
    id: &'static str,
    label: &'static str,
    checked: bool,
    on_change: impl Fn(&bool, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(
            Switch::new(id)
                .checked(checked)
                .accessibility_label(label)
                .on_change(move |next, _, window, cx| on_change(&next, window, cx))
                .child(
                    SwitchTrack::new(SharedString::from(format!("{id}-track")))
                        .checked(checked)
                        .w(px(32.))
                        .h(px(18.))
                        .p(px(2.))
                        .rounded_full()
                        .bg(if checked {
                            colors().primary
                        } else {
                            colors().input
                        })
                        .child(
                            SwitchThumb::new(checked)
                                .size(px(14.))
                                .rounded_full()
                                .bg(colors().foreground)
                                .ml(if checked { px(14.) } else { px(0.) }),
                        ),
                ),
        )
        .child(label)
}

fn frame_chip(frame: u32, active: bool, cx: &Context<TimelinePanel>) -> impl IntoElement {
    div()
        .id(("timeline-frame", frame as usize))
        .absolute()
        .left(px(11. + ROW_STEP * frame as f32))
        .top(px(7.))
        .w(px(21.))
        .h(px(16.))
        .rounded(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(10.))
        .text_color(white())
        .bg(if active {
            colors().primary
        } else {
            colors().accent
        })
        .child(SharedString::from((frame + 1).to_string()))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.edit(cx, |document| {
                document.set_current_frame(frame);
            });
        }))
}

fn render_image(thumbnail: &CelThumbnail) -> Option<Arc<RenderImage>> {
    let data = Bgra8::as_bytes(&thumbnail.straight_pixels).to_vec();
    let frame = ImageFrame::from_bgra(thumbnail.width, thumbnail.height, data, Duration::ZERO).ok()?;
    Some(Arc::new(RenderImage::from_frames([frame])))
}

fn cel(left: f32, top: f32, width: f32, image: Option<Arc<RenderImage>>) -> AnyElement {
    match image {
        Some(image) => img(ImageSource::Render(image))
            .object_fit(ObjectFit::Cover)
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(width))
            .h(px(25.))
            .rounded(px(5.))
            .border_1()
            .border_color(colors().input)
            .into_any_element(),
        None => div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(width))
            .h(px(25.))
            .rounded(px(5.))
            .border_1()
            .border_color(colors().input)
            .into_any_element(),
    }
}

fn layer_row(
    index: usize,
    display: usize,
    row: Row,
    is_active: bool,
    cx: &Context<TimelinePanel>,
) -> impl IntoElement {
    let id = row.id;
    let entity = cx.entity().downgrade();
    let (name, depth, is_visible, is_locked) =
        (row.name.clone(), row.depth, row.is_visible, row.is_locked);
    row_frame()
        .id(("timeline-layer", index))
        .absolute()
        .left_0()
        .top(px(ROW_TOP + ROW_STEP * display as f32))
        .when(is_active, |this| this.bg(colors().accent).rounded(px(4.)))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.edit(cx, |document| {
                document.set_active_layer(id);
            });
        }))
        .on_drag(LayerDrag(id), move |_, _, _, cx| {
            entity
                .update(cx, |this, cx| this.start_drag(id, cx))
                .ok();
            cx.new(|_| LayerDragPreview {
                name: name.clone(),
                depth,
                is_visible,
                is_locked,
            })
        })
        .child(
            div()
                .id(("timeline-eye", index))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(eye_icon(row.is_visible))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.edit(cx, |document| {
                        document.submit(OperationKind::SetLayer {
                            id,
                            change: LayerChange::Visible(!row.is_visible),
                        });
                    });
                })),
        )
        .child(
            div()
                .id(("timeline-lock", index))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(lock_icon(row.is_locked))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.edit(cx, |document| {
                        document.submit(OperationKind::SetLayer {
                            id,
                            change: LayerChange::Locked(!row.is_locked),
                        });
                    });
                })),
        )
        .when(row.is_group, |this| {
            this.child(
                div()
                    .id(("timeline-collapse", index))
                    .absolute()
                    .left(px(46. + INDENT * row.depth as f32))
                    .top(px(7.))
                    .w(px(12.))
                    .h(px(16.))
                    .text_size(px(10.))
                    .text_color(white())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(if row.is_collapsed { "▸" } else { "▾" })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_collapsed(id, cx);
                    })),
            )
        })
        .child(row_name(row.name, row.depth + usize::from(row.is_group)))
        .when_some(row.mask, |this, mask| {
            this.child(
                div()
                    .absolute()
                    .right(px(4.))
                    .top(px(9.))
                    .size(px(12.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(if mask.is_enabled {
                        white()
                    } else {
                        white().alpha(0.4)
                    })
                    .when(mask.is_editing, |this| this.bg(colors().primary)),
            )
        })
}

impl Render for TimelinePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (rows, active, frame_count, current_frame) = match &self.document {
            Some(document) => {
                let document = document.read(cx);
                (
                    visible_rows(document, &self.collapsed_layers()),
                    document.active_layer(),
                    document.frame_count(),
                    document.current_frame(),
                )
            }
            None => (Vec::new(), None, 0, 0),
        };
        if !cx.has_active_drag() {
            self.dragging = None;
            self.drop_target = None;
        }
        let (display, _) = drag_layout(&rows, self.dragging, self.drop_target);
        let ids: Vec<_> = rows.iter().map(|row| row.id).collect();
        let thumbnails = &self.update_thumbnails(&ids, window, cx);
        let cels: Vec<_> = rows
            .iter()
            .zip(&display)
            .filter_map(|(row, display)| Some((row, (*display)?)))
            .flat_map(|(row, index)| {
                let top = ROW_TOP + 2. + ROW_STEP * index as f32;
                row.cels.iter().map(move |(start, length)| {
                    cel(
                        9. + ROW_STEP * *start as f32,
                        top,
                        25. + ROW_STEP * (*length - 1) as f32,
                        thumbnails
                            .get(&(row.id, *start))
                            .cloned(),
                    )
                })
            })
            .collect();
        let indicator = self
            .drop_target
            .filter(|(_, place)| *place == DropPlace::Into)
            .and_then(|(target, _)| {
                let index = rows.iter().position(|row| row.id == target)?;
                let top = ROW_TOP + ROW_STEP * display[index]? as f32 + 30.;
                let left = 52. + INDENT * (rows[index].depth + 1) as f32;
                Some(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(160. - left))
                        .h(px(1.))
                        .bg(colors().primary),
                )
            });

        let track = div()
            .id("timeline-track")
            .absolute()
            .left(px(160.))
            .top_0()
            .right_0()
            .bottom_0()
            .border_l_1()
            .border_color(colors().surface)
            .overflow_x_scroll()
            .child(
                div()
                    .relative()
                    .w(px(ROW_STEP * frame_count as f32 + 12.))
                    .h_full()
                    .children(
                        (0..frame_count).map(|frame| frame_chip(frame, frame == current_frame, cx)),
                    )
                    .children(cels)
                    .child(
                        div()
                            .absolute()
                            .left(px(21. + ROW_STEP * current_frame as f32))
                            .top(px(20.))
                            .w(px(1.))
                            .bottom_0()
                            .bg(colors().primary),
                    ),
            );

        let layers = div()
            .absolute()
            .left_0()
            .top_0()
            .w(px(160.))
            .h_full()
            .bg(colors().surface)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .w(px(160.))
                    .h(px(30.))
                    .bg(colors().secondary)
                    .child(
                        div()
                            .id("timeline-add-layer")
                            .absolute()
                            .left(px(4.))
                            .top(px(5.))
                            .child(icon("icons/plus.svg", 20., 20., colors().foreground))
                            .on_click(cx.listener(|this, _, _, cx| this.add_layer(cx))),
                    ),
            )
            .children(rows.into_iter().zip(display).enumerate().filter_map(
                |(index, (row, display))| {
                    let is_active = active == Some(row.id);
                    Some(layer_row(index, display?, row, is_active, cx))
                },
            ))
            .children(indicator)
            .on_drag_move::<LayerDrag>(cx.listener(|this, event, _, cx| this.track_drop(event, cx)))
            .on_drop(cx.listener(|this, drag: &LayerDrag, _, cx| {
                this.drop_layer(drag.0, cx);
            }));

        let settings = self.active_layer(cx);
        let settings = self.settings(settings, window, cx);
        let frames = self.frame_strip(cx);

        div().size_full().flex().flex_col().child(settings).child(frames).child(
            div()
                .flex_1()
                .min_h(px(0.))
                .relative()
                .overflow_hidden()
                .child(track)
                .child(layers),
        )
    }
}
