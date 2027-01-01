use gpui::{
    BorrowAppContext as _, Bounds, ContentMask, Context, Modifiers, Pixels, Point, Window, black,
    fill, point, px, size, white,
};
use studio_core::{
    document::{CelPreview, Document, map_point, symmetric_pieces},
    layer::LayerId,
    operation::{FillOperation, OperationKind, TransformOperation},
    selection::{PixelRect, Selection, SelectionShape},
    space::DocumentPoint,
    symmetry::Symmetry,
};

use super::{ActiveCanvas, CanvasPanel, Gesture, StrokeInput};
use crate::{
    color_history::ColorHistory,
    documents::edit_document,
    palettes::Swatch,
    tools::{SelectMode, ToolKind, ToolManager},
};

const IDENTITY: [f64; 6] = [1., 0., 0., 1., 0., 0.];

const HANDLE_RADIUS: f32 = 8.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Combine {
    Replace,
    Add,
    Subtract,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Handle {
    Move,
    Corner(usize),
    Rotate,
}

pub(super) struct TransformSession {
    layer: LayerId,
    frame: u32,
    selection: Option<Selection>,
    bounds: PixelRect,
    matrix: [f64; 6],
    symmetry: Option<Symmetry>,
}

fn multiply(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

fn invert(m: [f64; 6]) -> Option<[f64; 6]> {
    let determinant = m[0] * m[3] - m[1] * m[2];
    if determinant.abs() < 1e-12 {
        return None;
    }
    let a = m[3] / determinant;
    let b = -m[1] / determinant;
    let c = -m[2] / determinant;
    let d = m[0] / determinant;
    Some([a, b, c, d, -(a * m[4] + c * m[5]), -(b * m[4] + d * m[5])])
}

fn translate(x: f64, y: f64) -> [f64; 6] {
    [1., 0., 0., 1., x, y]
}

fn corners(rect: PixelRect) -> [(f64, f64); 4] {
    let (x0, y0) = (rect.x as f64, rect.y as f64);
    let (x1, y1) = (rect.right() as f64, rect.bottom() as f64);
    [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

fn symmetric_session(document: &Document, layer: LayerId, frame: u32, symmetry: Symmetry) -> Option<TransformSession> {
    let size = document.size();
    let (width, height) = (size.width as f64, size.height as f64);
    let margin = width.max(height);
    let base = document.selection().cloned().unwrap_or_else(|| Selection {
        shapes: vec![SelectionShape {
            points: vec![
                (-margin, -margin),
                (width + margin, -margin),
                (width + margin, height + margin),
                (-margin, height + margin),
            ],
            subtract: false,
        }],
    });
    let radius = (width + height + margin) * 4.;
    let sector = symmetry.sector();
    (0..symmetry.count as u32).find_map(|index| {
        let shifted = Symmetry {
            angle: symmetry.angle + sector * index as f64,
            ..symmetry
        };
        let primary = shifted.primary(&base, radius);
        if primary.is_empty() {
            return None;
        }
        let bounds = document.content_bounds(layer, frame, Some(&primary))?;
        Some(TransformSession {
            layer,
            frame,
            selection: Some(primary),
            bounds,
            matrix: IDENTITY,
            symmetry: Some(shifted),
        })
    })
}

fn moved_pieces(selection: &Option<Selection>, matrix: [f64; 6], symmetry: Option<Symmetry>) -> Selection {
    Selection {
        shapes: symmetric_pieces(selection.as_ref(), matrix, symmetry.as_ref())
            .into_iter()
            .flat_map(|(selection, matrix)| {
                selection.into_iter().flat_map(move |selection| {
                    selection.shapes.into_iter().map(move |mut shape| {
                        for point in &mut shape.points {
                            *point = map_point(matrix, point.0, point.1);
                        }
                        shape
                    })
                })
            })
            .collect(),
    }
}

impl CanvasPanel {
    fn active_symmetry(&self, cx: &Context<Self>) -> Option<Symmetry> {
        self.document.as_ref()?.read(cx).active_symmetry()
    }

    fn document_point(&self, position: Point<Pixels>, window: &Window) -> Option<DocumentPoint> {
        self.to_document(position, window)
    }

    pub(super) fn to_screen(&self, x: f64, y: f64) -> Option<Point<f32>> {
        let (pan, bounds) = (self.pan?, self.bounds?);
        let scale_factor = self.scale_factor as f64;
        let scale = self.zoom as f64 * scale_factor;
        let mut ux = x * scale + pan.x as f64;
        let mut uy = y * scale + pan.y as f64;
        if self.rotation != 0. {
            let cx = f32::from(bounds.size.width) as f64 * scale_factor / 2.;
            let cy = f32::from(bounds.size.height) as f64 * scale_factor / 2.;
            let (sin, cos) = (self.rotation as f64).to_radians().sin_cos();
            let (dx, dy) = (ux - cx, uy - cy);
            ux = cos * dx - sin * dy + cx;
            uy = sin * dx + cos * dy + cy;
        }
        Some(point(
            (ux + f32::from(bounds.origin.x) as f64 * scale_factor) as f32,
            (uy + f32::from(bounds.origin.y) as f64 * scale_factor) as f32,
        ))
    }

    pub(super) fn edit_gesture(
        &mut self,
        tool: ToolKind,
        position: Point<Pixels>,
        modifiers: Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Gesture> {
        let document = self.document.clone()?;
        let at = self.document_point(position, window)?;
        match tool {
            ToolKind::Move => {
                let (layer, frame, base) = {
                    let document = document.read(cx);
                    let layer = document.active_layer()?;
                    let frame = document.current_frame();
                    if !document.can_edit(layer, frame) {
                        return None;
                    }
                    (layer, frame, document.cel_offset(layer, frame)?)
                };
                Some(Gesture::Move {
                    layer,
                    frame,
                    origin: at,
                    base,
                    offset: base,
                })
            }
            ToolKind::Select => Some(Gesture::Select {
                origin: position,
                start: at,
                current: at,
                combine: if modifiers.shift {
                    Combine::Add
                } else if modifiers.alt {
                    Combine::Subtract
                } else {
                    Combine::Replace
                },
                moved: false,
            })
            .inspect(|_| {
                self.lasso.clear();
                self.lasso.push((at.x, at.y));
            }),
            ToolKind::Fill => {
                self.fill_at(at, cx);
                None
            }
            ToolKind::Transform => {
                if self.transform.is_none() {
                    self.start_transform(cx);
                }
                let session = self.transform.as_ref()?;
                let handle = self.hit_handle(session, position, at);
                Some(Gesture::Transform {
                    handle,
                    origin: at,
                    matrix: session.matrix,
                })
            }
            _ => None,
        }
    }

    pub(super) fn drag_edit(
        &mut self,
        input: StrokeInput,
        gesture: Gesture,
        position: Point<Pixels>,
        modifiers: Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.document_point(position, window) else {
            return;
        };
        match gesture {
            Gesture::Move {
                layer,
                frame,
                origin,
                base,
                offset,
            } => {
                let next = (
                    base.0 + (at.x - origin.x).round() as i32,
                    base.1 + (at.y - origin.y).round() as i32,
                );
                if next == offset {
                    return;
                }
                self.gesture = Some((
                    input,
                    Gesture::Move {
                        layer,
                        frame,
                        origin,
                        base,
                        offset: next,
                    },
                ));
                if let Some(document) = &self.document {
                    edit_document(document, cx, |document| {
                        document.set_preview(layer, frame, CelPreview::Offset(next.0, next.1))
                    });
                }
            }
            Gesture::Select {
                origin,
                start,
                combine,
                moved,
                ..
            } => {
                let distance = position - origin;
                let moved = moved || f32::from(distance.x).abs() + f32::from(distance.y).abs() > 3.;
                if cx.global::<ToolManager>().select_mode() == SelectMode::Lasso
                    && self.lasso.last().is_none_or(|last| {
                        (last.0 - at.x).abs() + (last.1 - at.y).abs() > 0.5 / self.zoom as f64
                    })
                {
                    self.lasso.push((at.x, at.y));
                }
                self.gesture = Some((
                    input,
                    Gesture::Select {
                        origin,
                        start,
                        current: at,
                        combine,
                        moved,
                    },
                ));
                cx.notify();
            }
            Gesture::Transform {
                handle,
                origin,
                matrix,
            } => {
                let Some(session) = &self.transform else {
                    return;
                };
                let next = match handle {
                    Handle::Move => multiply(translate(at.x - origin.x, at.y - origin.y), matrix),
                    Handle::Corner(index) => {
                        let Some(inverse) = invert(matrix) else {
                            return;
                        };
                        let points = corners(session.bounds);
                        let anchor = points[(index + 2) % 4];
                        let corner = points[index];
                        let local = map_point(inverse, at.x, at.y);
                        let span = (corner.0 - anchor.0, corner.1 - anchor.1);
                        let mut sx = (local.0 - anchor.0) / span.0;
                        let mut sy = (local.1 - anchor.1) / span.1;
                        if modifiers.shift {
                            let uniform = sx.abs().max(sy.abs());
                            sx = uniform.copysign(sx);
                            sy = uniform.copysign(sy);
                        }
                        if sx.abs() < 1e-3 || sy.abs() < 1e-3 {
                            return;
                        }
                        let scale = [sx, 0., 0., sy, 0., 0.];
                        multiply(
                            matrix,
                            multiply(
                                translate(anchor.0, anchor.1),
                                multiply(scale, translate(-anchor.0, -anchor.1)),
                            ),
                        )
                    }
                    Handle::Rotate => {
                        let centre = {
                            let rect = session.bounds;
                            map_point(
                                matrix,
                                rect.x as f64 + rect.width as f64 / 2.,
                                rect.y as f64 + rect.height as f64 / 2.,
                            )
                        };
                        let start = (origin.y - centre.1).atan2(origin.x - centre.0);
                        let now = (at.y - centre.1).atan2(at.x - centre.0);
                        let mut angle = (now - start).to_degrees();
                        if modifiers.shift {
                            angle = (angle / 15.).round() * 15.;
                        }
                        let (sin, cos) = angle.to_radians().sin_cos();
                        let rotation = [cos, sin, -sin, cos, 0., 0.];
                        multiply(
                            translate(centre.0, centre.1),
                            multiply(rotation, multiply(translate(-centre.0, -centre.1), matrix)),
                        )
                    }
                };
                if let Some(session) = &mut self.transform {
                    session.matrix = next;
                }
                self.preview_transform(cx);
            }
            _ => {}
        }
    }

    pub(super) fn finish_edit(&mut self, gesture: Gesture, cancelled: bool, cx: &mut Context<Self>) {
        match gesture {
            Gesture::Move {
                layer,
                frame,
                base,
                offset,
                ..
            } => {
                let Some(document) = self.document.clone() else {
                    return;
                };
                edit_document(&document, cx, |document| {
                    document.clear_preview();
                    if !cancelled && offset != base {
                        document.submit(OperationKind::MoveCel {
                            layer,
                            frame,
                            offset,
                        });
                    }
                });
            }
            Gesture::Select {
                start,
                current,
                combine,
                moved,
                ..
            } => {
                let points = std::mem::take(&mut self.lasso);
                if cancelled {
                    return;
                }
                if !moved {
                    if combine == Combine::Replace {
                        self.set_selection(None, cx);
                    }
                    return;
                }
                let points = match cx.global::<ToolManager>().select_mode() {
                    SelectMode::Rect => {
                        let x0 = start.x.min(current.x).round();
                        let y0 = start.y.min(current.y).round();
                        let x1 = start.x.max(current.x).round();
                        let y1 = start.y.max(current.y).round();
                        if x1 <= x0 || y1 <= y0 {
                            return;
                        }
                        vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
                    }
                    SelectMode::Lasso => points,
                };
                if points.len() < 3 {
                    return;
                }
                let shape = SelectionShape {
                    points,
                    subtract: combine == Combine::Subtract,
                };
                let shapes = match self.active_symmetry(cx) {
                    Some(symmetry) => symmetry.mirror_selection(&Selection { shapes: vec![shape] }).shapes,
                    None => vec![shape],
                };
                let current = self.selection(cx);
                let selection = match combine {
                    Combine::Replace => Some(Selection { shapes }),
                    Combine::Add => {
                        let mut selection = current.unwrap_or_default();
                        selection.shapes.extend(shapes);
                        Some(selection)
                    }
                    Combine::Subtract => current.map(|mut selection| {
                        selection.shapes.extend(shapes);
                        selection
                    }),
                };
                self.set_selection(selection.filter(|selection| !selection.is_empty()), cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn fill_at(&mut self, at: DocumentPoint, cx: &mut Context<Self>) {
        let Some(document) = self.document.clone() else {
            return;
        };
        let tools = cx.global::<ToolManager>();
        let settings = tools.fill_settings();
        let color = tools.stroke_color();
        let used = tools.paint_color();
        edit_document(&document, cx, |document| {
            let selection = document.selection().cloned();
            let Some(layer) = document.active_layer() else {
                return;
            };
            let reference = if settings.all_layers {
                document.shown_layers()
            } else {
                Vec::new()
            };
            document.submit(OperationKind::Fill(FillOperation {
                layer,
                frame: document.current_frame(),
                seed: (at.x.floor() as i32, at.y.floor() as i32),
                color,
                tolerance: settings.tolerance,
                reference,
                gap: settings.gap,
                selection,
                symmetry: document.active_symmetry(),
            }));
        });
        if let Some(used) = used {
            let space = document.read(cx).color_space();
            ColorHistory::record(Swatch { color: used, space }, cx);
        }
    }

    pub(super) fn start_transform(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self.document.clone() else {
            return;
        };
        let session = {
            let document = document.read(cx);
            document.active_layer().and_then(|layer| {
                let frame = document.current_frame();
                if !document.can_edit(layer, frame) {
                    return None;
                }
                if let Some(symmetry) = document.active_symmetry() {
                    return symmetric_session(document, layer, frame, symmetry);
                }
                let bounds = document.content_bounds(layer, frame, document.selection())?;
                Some(TransformSession {
                    layer,
                    frame,
                    selection: document.selection().cloned(),
                    bounds,
                    matrix: IDENTITY,
                    symmetry: None,
                })
            })
        };
        self.transform = session;
        self.sync_transforming(cx);
        cx.notify();
    }

    fn preview_transform(&mut self, cx: &mut Context<Self>) {
        let (Some(document), Some(session)) = (self.document.clone(), &self.transform) else {
            return;
        };
        let preview = CelPreview::Transform {
            selection: session.selection.clone(),
            matrix: session.matrix,
            filter: cx.global::<ToolManager>().transform_filter(),
            symmetry: session.symmetry,
        };
        let (layer, frame) = (session.layer, session.frame);
        edit_document(&document, cx, |document| document.set_preview(layer, frame, preview));
        cx.notify();
    }

    pub fn apply_transform(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.transform.take() else {
            return;
        };
        if let Some(document) = self.document.clone() {
            let filter = cx.global::<ToolManager>().transform_filter();
            let matrix = session.matrix;
            let selection = session.selection.clone();
            let symmetry = session.symmetry;
            let failed = edit_document(&document, cx, |document| {
                document.clear_preview();
                if matrix == IDENTITY {
                    return false;
                }
                document.group(|document| {
                    let applied = document.submit(OperationKind::Transform(TransformOperation {
                        layer: session.layer,
                        frame: session.frame,
                        selection: selection.clone(),
                        matrix,
                        filter,
                        symmetry,
                    }));
                    if symmetry.is_some() {
                        if applied && document.selection().is_some() {
                            document.set_selection(Some(moved_pieces(&selection, matrix, symmetry)));
                        }
                    } else if let Some(mut selection) = document.selection().cloned().filter(|_| applied) {
                        for shape in &mut selection.shapes {
                            for point in &mut shape.points {
                                *point = map_point(matrix, point.0, point.1);
                            }
                        }
                        document.set_selection(Some(selection));
                    }
                    !applied
                })
            });
            let [a, b, c, d, _, _] = matrix;
            if failed && a * d - b * c != 0. {
                crate::file::warn("변형 결과가 너무 커서 적용하지 못했습니다.".into(), cx);
            }
        }
        self.sync_transforming(cx);
        cx.notify();
    }

    pub fn cancel_transform(&mut self, cx: &mut Context<Self>) {
        if self.transform.take().is_none() {
            return;
        }
        if let Some(document) = self.document.clone() {
            edit_document(&document, cx, |document| document.clear_preview());
        }
        self.sync_transforming(cx);
        cx.notify();
    }

    pub fn refresh_transform(&mut self, cx: &mut Context<Self>) {
        if self.transform.is_some() {
            self.preview_transform(cx);
        }
    }

    pub fn view_centre(&self) -> Option<DocumentPoint> {
        let (pan, bounds) = (self.pan?, self.bounds?);
        let scale_factor = self.scale_factor as f64;
        let scale = self.zoom as f64 * scale_factor;
        let x = f32::from(bounds.size.width) as f64 * scale_factor / 2.;
        let y = f32::from(bounds.size.height) as f64 * scale_factor / 2.;
        Some(DocumentPoint::new(
            (x - pan.x as f64) / scale,
            (y - pan.y as f64) / scale,
        ))
    }

    pub fn deselect(&mut self, cx: &mut Context<Self>) {
        self.set_selection(None, cx);
        cx.notify();
    }

    fn selection(&self, cx: &Context<Self>) -> Option<Selection> {
        self.document.as_ref()?.read(cx).selection().cloned()
    }

    fn set_selection(&mut self, selection: Option<Selection>, cx: &mut Context<Self>) {
        if let Some(document) = self.document.clone() {
            edit_document(&document, cx, |document| document.set_selection(selection));
        }
    }

    fn sync_transforming(&mut self, cx: &mut Context<Self>) {
        let transforming = self.transform.is_some();
        if cx
            .try_global::<ActiveCanvas>()
            .is_some_and(|active| active.transforming == transforming)
        {
            return;
        }
        cx.update_global(|active: &mut ActiveCanvas, _| active.transforming = transforming);
    }

    fn hit_handle(&self, session: &TransformSession, position: Point<Pixels>, at: DocumentPoint) -> Handle {
        let scale_factor = self.scale_factor;
        let pointer = point(
            f32::from(position.x) * scale_factor,
            f32::from(position.y) * scale_factor,
        );
        for (index, (x, y)) in corners(session.bounds).into_iter().enumerate() {
            let (x, y) = map_point(session.matrix, x, y);
            if let Some(screen) = self.to_screen(x, y)
                && (screen.x - pointer.x).abs().max((screen.y - pointer.y).abs())
                    <= HANDLE_RADIUS * scale_factor
            {
                return Handle::Corner(index);
            }
        }
        let inside = invert(session.matrix).is_some_and(|inverse| {
            let (x, y) = map_point(inverse, at.x, at.y);
            let rect = session.bounds;
            x >= rect.x as f64
                && y >= rect.y as f64
                && x <= rect.right() as f64
                && y <= rect.bottom() as f64
        });
        if inside { Handle::Move } else { Handle::Rotate }
    }

    pub(super) fn paint_overlays(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.transform.is_some() && cx.global::<ToolManager>().effective() != ToolKind::Transform {
            self.cancel_transform(cx);
        }
        let scale_factor = window.scale_factor();
        let mut outlines: Vec<Vec<(f64, f64)>> = Vec::new();
        let symmetric = self.transform.as_ref().filter(|session| session.symmetry.is_some());
        if let Some(session) = symmetric {
            if self.selection(cx).is_some() {
                let moved = moved_pieces(&session.selection, session.matrix, session.symmetry);
                outlines.extend(moved.shapes.into_iter().map(|shape| shape.points));
            }
            for (_, matrix) in symmetric_pieces(session.selection.as_ref(), session.matrix, session.symmetry.as_ref())
                .into_iter()
                .skip(1)
            {
                let copy = multiply(matrix, invert(session.matrix).unwrap_or(IDENTITY));
                outlines.push(
                    corners(session.bounds)
                        .into_iter()
                        .map(|(x, y)| {
                            let (x, y) = map_point(session.matrix, x, y);
                            map_point(copy, x, y)
                        })
                        .collect(),
                );
            }
        } else if let Some(selection) = &self.selection(cx) {
            let matrix = self
                .transform
                .as_ref()
                .filter(|session| session.selection.is_some())
                .map_or(IDENTITY, |session| session.matrix);
            outlines.extend(selection.shapes.iter().map(|shape| {
                shape
                    .points
                    .iter()
                    .map(|&(x, y)| map_point(matrix, x, y))
                    .collect()
            }));
        }
        if let Some((_, Gesture::Select { start, current, moved: true, .. })) = self.gesture {
            match cx.global::<ToolManager>().select_mode() {
                SelectMode::Rect => outlines.push(vec![
                    (start.x, start.y),
                    (current.x, start.y),
                    (current.x, current.y),
                    (start.x, current.y),
                ]),
                SelectMode::Lasso => outlines.push(self.lasso.clone()),
            }
        }
        let mut handles = Vec::new();
        if let Some(session) = &self.transform {
            let quad: Vec<_> = corners(session.bounds)
                .into_iter()
                .map(|(x, y)| map_point(session.matrix, x, y))
                .collect();
            handles.extend(quad.iter().filter_map(|&(x, y)| self.to_screen(x, y)));
            outlines.push(quad);
        }
        let paths: Vec<Vec<Point<f32>>> = outlines
            .iter()
            .map(|outline| {
                outline
                    .iter()
                    .filter_map(|&(x, y)| self.to_screen(x, y))
                    .collect()
            })
            .collect();
        window.with_content_mask(Some(ContentMask { bounds, ..Default::default() }), |window| {
            let dot = |window: &mut Window, x: f32, y: f32, light: bool| {
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(x / scale_factor), px(y / scale_factor)),
                        size(px(1. / scale_factor), px(1. / scale_factor)),
                    ),
                    if light { white() } else { black() },
                ));
            };
            for path in &paths {
                if path.len() < 2 {
                    continue;
                }
                let mut counter = 0usize;
                let mut last = None;
                for (index, from) in path.iter().enumerate() {
                    let to = path[(index + 1) % path.len()];
                    let steps = (to.x - from.x).abs().max((to.y - from.y).abs()).ceil().max(1.) as usize;
                    for step in 0..steps {
                        let t = step as f32 / steps as f32;
                        let x = (from.x + (to.x - from.x) * t).floor();
                        let y = (from.y + (to.y - from.y) * t).floor();
                        if last == Some((x, y)) {
                            continue;
                        }
                        last = Some((x, y));
                        dot(window, x, y, (counter / 4) % 2 == 0);
                        counter += 1;
                    }
                }
            }
            let half = 4. * scale_factor;
            for handle in &handles {
                let x = (handle.x - half).round();
                let y = (handle.y - half).round();
                let side = (half * 2.).round();
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(x / scale_factor), px(y / scale_factor)),
                        size(px(side / scale_factor), px(side / scale_factor)),
                    ),
                    black(),
                ));
                window.paint_quad(fill(
                    Bounds::new(
                        point(px((x + 1.) / scale_factor), px((y + 1.) / scale_factor)),
                        size(px((side - 2.) / scale_factor), px((side - 2.) / scale_factor)),
                    ),
                    white(),
                ));
            }
        });
    }
}
