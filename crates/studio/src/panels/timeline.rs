use std::{collections::HashMap, num::NonZeroU32, sync::Arc, time::Duration};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, DragMoveEvent, Entity, ImageFrame, ImageSource,
    InteractiveElement, IntoElement, MouseButton, ObjectFit, ParentElement, Render,
    RenderImage, SharedString, StatefulInteractiveElement, Styled, StyledImage, Subscription,
    Window, div, img, px, white,
};
use studio_core::{
    document::{Document, DocumentEvent},
    layer::{
        Layer, LayerId, LayerKind,
        raster::{CelThumbnail, Raster, RasterCel, RasterSpan},
    },
    pixel::Bgra8,
};

use studio_shell::{theme::colors, widgets::icon};

use crate::documents::{DocumentChanged, DocumentManager, edit_document};

const ROW_TOP: f32 = 30.;
const ROW_STEP: f32 = 31.;
const INDENT: f32 = 12.;

pub struct TimelinePanel {
    document: Option<Entity<Document>>,
    _manager: Subscription,
    _document: Vec<Subscription>,
    drop_target: Option<(LayerId, DropPlace)>,
    thumbnails: HashMap<*const CelThumbnail, (Arc<CelThumbnail>, Option<Arc<RenderImage>>)>,
}

struct Row {
    id: LayerId,
    depth: usize,
    name: SharedString,
    is_visible: bool,
    is_locked: bool,
    is_group: bool,
    cels: Vec<(u32, u32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DropPlace {
    Above,
    Below,
    Into,
}

struct LayerDrag(LayerId);

struct LayerDragPreview(SharedString);

impl Render for LayerDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().text_color(white()).child(self.0.clone())
    }
}

impl TimelinePanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            document: None,
            _manager: cx.observe_global::<DocumentManager>(|this, cx| this.follow_active(cx)),
            _document: Vec::new(),
            drop_target: None,
            thumbnails: HashMap::new(),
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
                for span in raster.spans() {
                    if let Some(thumbnail) =
                        span.cel().and_then(|cel| cel.thumbnail(document.size()))
                    {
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
                    start = start.saturating_add(span.length().get());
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

    fn add_layer(&mut self, cx: &mut Context<Self>) {
        self.edit(cx, |document| {
            let count = rows(document).len();
            let (parent, index) = match document.active_layer() {
                Some(active) => {
                    let parent = document.parent(active).flatten();
                    let index = document
                        .children(parent)
                        .and_then(|children| children.iter().position(|child| *child == active))
                        .map_or(0, |position| position + 1);
                    (parent, index)
                }
                None => (None, document.root().len()),
            };
            let length = NonZeroU32::new(document.frame_count()).unwrap_or(NonZeroU32::MIN);
            let layer = Layer::new(
                format!("Layer {}", count + 1),
                LayerKind::Raster(Raster::new(vec![RasterSpan::new(
                    length,
                    Some(RasterCel::new()),
                )])),
            );
            if let Some(id) = document.add_layer(layer, parent, index) {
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

    fn track_drop(
        &mut self,
        row: LayerId,
        is_group: bool,
        event: &DragMoveEvent<LayerDrag>,
        cx: &mut Context<Self>,
    ) {
        let position = event.event.position;
        let over = event.bounds.contains(&position);
        let next = over
            .then(|| {
                let place = if position.y < event.bounds.center().y {
                    DropPlace::Above
                } else if is_group {
                    DropPlace::Into
                } else {
                    DropPlace::Below
                };
                (row, place)
            })
            .filter(|(target, place)| self.accepts_drop(event.drag(cx).0, *target, *place, cx));
        let previous = self.drop_target;
        if next == previous || (!over && previous.is_some_and(|(at, _)| at != row)) {
            return;
        }
        self.drop_target = next;
        cx.notify();
    }

    fn drop_layer(&mut self, id: LayerId, cx: &mut Context<Self>) {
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
            if document.move_layer(id, parent, index) {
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
    let mut rows = Vec::new();
    collect_rows(document, document.root(), 0, &mut rows);
    rows
}

fn collect_rows(document: &Document, ids: &[LayerId], depth: usize, rows: &mut Vec<Row>) {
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
                LayerKind::Raster(raster) => cel_spans(raster),
                _ => Vec::new(),
            },
        });
        if let LayerKind::Group(group) = layer.kind() {
            collect_rows(document, group.children(), depth + 1, rows);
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
    row: Row,
    is_active: bool,
    cx: &Context<TimelinePanel>,
) -> impl IntoElement {
    let id = row.id;
    let is_group = row.is_group;
    let name = row.name.clone();
    div()
        .id(("timeline-layer", index))
        .absolute()
        .left_0()
        .top(px(ROW_TOP + ROW_STEP * index as f32))
        .w(px(160.))
        .h(px(30.))
        .flex()
        .items_center()
        .p(px(4.))
        .when(is_active, |this| this.bg(colors().accent))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.edit(cx, |document| {
                document.set_active_layer(id);
            });
        }))
        .on_drag(LayerDrag(id), move |_, _, _, cx| {
            let name = name.clone();
            cx.new(|_| LayerDragPreview(name))
        })
        .on_drag_move::<LayerDrag>(cx.listener(move |this, event, _, cx| {
            this.track_drop(id, is_group, event, cx);
        }))
        .on_drop(cx.listener(|this, drag: &LayerDrag, _, cx| {
            this.drop_layer(drag.0, cx);
        }))
        .child(
            div()
                .id(("timeline-eye", index))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(icon(
                    if row.is_visible {
                        "icons/eye.svg"
                    } else {
                        "icons/eye_off.svg"
                    },
                    20.,
                    20.,
                    colors().foreground,
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.edit(cx, |document| {
                        document.set_layer_visible(id, !row.is_visible);
                    });
                })),
        )
        .child(
            div()
                .id(("timeline-lock", index))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(icon(
                    if row.is_locked {
                        "icons/lock.svg"
                    } else {
                        "icons/unlock.svg"
                    },
                    20.,
                    20.,
                    colors().foreground,
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.edit(cx, |document| {
                        document.set_layer_locked(id, !row.is_locked);
                    });
                })),
        )
        .child(
            div()
                .absolute()
                .left(px(52. + INDENT * row.depth as f32))
                .text_color(white())
                .child(row.name),
        )
}

impl Render for TimelinePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (rows, active, frame_count, current_frame) = match &self.document {
            Some(document) => {
                let document = document.read(cx);
                (
                    rows(document),
                    document.active_layer(),
                    document.frame_count(),
                    document.current_frame(),
                )
            }
            None => (Vec::new(), None, 0, 0),
        };
        let ids: Vec<_> = rows.iter().map(|row| row.id).collect();
        let thumbnails = &self.update_thumbnails(&ids, window, cx);
        let cels: Vec<_> = rows
            .iter()
            .enumerate()
            .flat_map(|(index, row)| {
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
            .filter(|_| cx.has_active_drag())
            .and_then(|(target, place)| {
                let index = rows.iter().position(|row| row.id == target)?;
                let row_top = ROW_TOP + ROW_STEP * index as f32;
                let (top, depth) = match place {
                    DropPlace::Above => (row_top - 1., rows[index].depth),
                    DropPlace::Below => (row_top + 30., rows[index].depth),
                    DropPlace::Into => (row_top + 30., rows[index].depth + 1),
                };
                let left = 52. + INDENT * depth as f32;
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
            .absolute()
            .left(px(160.))
            .top_0()
            .right_0()
            .bottom_0()
            .border_l_1()
            .border_color(colors().surface)
            .children((0..frame_count).map(|frame| frame_chip(frame, frame == current_frame, cx)))
            .children(cels)
            .child(
                div()
                    .absolute()
                    .left(px(21. + ROW_STEP * current_frame as f32))
                    .top(px(20.))
                    .w(px(1.))
                    .bottom_0()
                    .bg(colors().primary),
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
            .children(rows.into_iter().enumerate().map(|(index, row)| {
                let is_active = active == Some(row.id);
                layer_row(index, row, is_active, cx)
            }))
            .children(indicator);

        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .child(track)
            .child(layers)
    }
}
