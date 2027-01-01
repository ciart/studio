use gpui::{
    App, BorrowAppContext as _, Bounds, ContentMask, Context, Modifiers, PathBuilder, Pixels, Point, Window,
    black, fill, hsla, point, px, size, white,
};
use studio_core::{
    document::Document,
    selection::PixelRect,
    space::DocumentPoint,
    symmetry::{Symmetry, sin_cos_degrees},
};

use super::{ActiveCanvas, CanvasPanel, Gesture, StrokeInput};
use crate::{
    documents::edit_document,
    tools::{ToolKind, ToolManager},
};

const HANDLE_DISTANCE: f32 = 72.;

const HANDLE_HIT: f32 = 14.;

const TOUCH_HIT: f32 = 28.;

const SNAP_DISTANCE: f64 = 10.;

const ANGLE_STEP: f64 = 15.;

const ANGLE_MAGNET: f64 = 2.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RulerPart {
    Create,
    Center,
    Handle(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SymmetryAnchor {
    Canvas,
    Selection,
    Layer,
}

fn snap_angle(degrees: f64, shift: bool) -> f64 {
    let stepped = (degrees / ANGLE_STEP).round() * ANGLE_STEP;
    let angle = if shift || (degrees - stepped).abs() <= ANGLE_MAGNET {
        stepped
    } else {
        (degrees * 10.).round() / 10.
    };
    angle.rem_euclid(360.)
}

fn rect_center(rect: PixelRect) -> DocumentPoint {
    DocumentPoint::new(
        rect.x as f64 + rect.width as f64 / 2.,
        rect.y as f64 + rect.height as f64 / 2.,
    )
}

fn anchor_point(document: &Document, anchor: SymmetryAnchor) -> Option<DocumentPoint> {
    match anchor {
        SymmetryAnchor::Canvas => {
            let size = document.size();
            Some(DocumentPoint::new(size.width as f64 / 2., size.height as f64 / 2.))
        }
        SymmetryAnchor::Selection => document.selection()?.bounds().map(rect_center),
        SymmetryAnchor::Layer => {
            let layer = document.active_layer()?;
            document
                .content_bounds(layer, document.current_frame(), None)
                .map(rect_center)
        }
    }
}

fn snap_targets(document: &Document) -> Vec<DocumentPoint> {
    let size = document.size();
    let (w, h) = (size.width as f64, size.height as f64);
    let mut targets = Vec::new();
    for x in [0., w / 2., w] {
        for y in [0., h / 2., h] {
            targets.push(DocumentPoint::new(x, y));
        }
    }
    targets.extend(anchor_point(document, SymmetryAnchor::Selection));
    targets.extend(anchor_point(document, SymmetryAnchor::Layer));
    targets
}

impl CanvasPanel {
    pub(super) fn ruler(&self, cx: &App) -> Option<Symmetry> {
        self.document.as_ref()?.read(cx).symmetry()
    }

    fn set_ruler(&mut self, ruler: Option<Symmetry>, cx: &mut Context<Self>) {
        if let Some(document) = self.document.clone() {
            edit_document(&document, cx, |document| document.set_symmetry(ruler));
        }
        self.sync_symmetry(cx);
        cx.notify();
    }

    fn snap_point(&self, point: DocumentPoint, modifiers: Modifiers, cx: &App) -> DocumentPoint {
        if !modifiers.alt
            && let Some(document) = &self.document
        {
            let reach = SNAP_DISTANCE / self.zoom as f64;
            let nearest = snap_targets(document.read(cx))
                .into_iter()
                .map(|target| (target, (target - point).length()))
                .filter(|(_, distance)| *distance <= reach)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((target, _)) = nearest {
                return target;
            }
        }
        DocumentPoint::new((point.x * 2.).round() / 2., (point.y * 2.).round() / 2.)
    }

    fn handle_point(&self, ruler: &Symmetry, angle: f64) -> Option<Point<f32>> {
        let distance = HANDLE_DISTANCE as f64 / self.zoom as f64;
        let (sin, cos) = sin_cos_degrees(angle);
        self.to_screen(ruler.center.x + cos * distance, ruler.center.y + sin * distance)
    }

    fn hit_ruler(&self, ruler: &Symmetry, position: Point<Pixels>, touch: bool) -> Option<RulerPart> {
        let scale_factor = self.scale_factor;
        let reach = if touch { TOUCH_HIT } else { HANDLE_HIT } * scale_factor;
        let pointer = point(f32::from(position.x) * scale_factor, f32::from(position.y) * scale_factor);
        let near = |target: Point<f32>| (target.x - pointer.x).hypot(target.y - pointer.y) <= reach;
        let handles = ruler.line_angles();
        for (index, angle) in handles.iter().enumerate() {
            if self.handle_point(ruler, *angle).is_some_and(near) {
                return Some(RulerPart::Handle(index));
            }
        }
        self.to_screen(ruler.center.x, ruler.center.y)
            .filter(|center| near(*center))
            .map(|_| RulerPart::Center)
    }

    pub(super) fn symmetry_gesture(
        &mut self,
        position: Point<Pixels>,
        touch: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Gesture> {
        let at = self.to_document(position, window)?;
        let previous = self.ruler(cx);
        let part = previous.and_then(|ruler| self.hit_ruler(&ruler, position, touch));
        let ruler = match (part, previous) {
            (Some(_), Some(ruler)) => ruler,
            _ if touch && previous.is_some() => return None,
            _ => {
                let base = previous.unwrap_or_default();
                let ruler = Symmetry {
                    center: self.snap_point(at, Modifiers::default(), cx),
                    ..base
                };
                self.set_ruler(Some(ruler), cx);
                ruler
            }
        };
        Some(Gesture::Symmetry {
            part: part.unwrap_or(RulerPart::Create),
            origin: at,
            ruler,
            previous,
        })
    }

    pub(super) fn drag_symmetry(
        &mut self,
        _input: StrokeInput,
        gesture: Gesture,
        position: Point<Pixels>,
        modifiers: Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Gesture::Symmetry { part, origin, ruler, .. } = gesture else {
            return;
        };
        let Some(at) = self.to_document(position, window) else {
            return;
        };
        let pointed = |from: DocumentPoint| -> Option<f64> {
            let delta = at - from;
            (delta.length() * self.zoom as f64 > 4.).then(|| delta.y.atan2(delta.x).to_degrees())
        };
        let next = match part {
            RulerPart::Create => {
                let Some(angle) = pointed(ruler.center) else {
                    return;
                };
                Symmetry {
                    angle: snap_angle(angle, modifiers.shift),
                    ..ruler
                }
            }
            RulerPart::Center => Symmetry {
                center: self.snap_point(ruler.center + (at - origin), modifiers, cx),
                ..ruler
            },
            RulerPart::Handle(index) => {
                let Some(angle) = pointed(ruler.center) else {
                    return;
                };
                let offset = ruler.sector() * index as f64;
                Symmetry {
                    angle: (snap_angle(angle, modifiers.shift) - offset).rem_euclid(360.),
                    ..ruler
                }
            }
        };
        if self.ruler(cx) != Some(next) {
            self.set_ruler(Some(next), cx);
        }
    }

    pub(super) fn finish_symmetry(&mut self, gesture: Gesture, cancelled: bool, cx: &mut Context<Self>) {
        if let Gesture::Symmetry { previous, .. } = gesture
            && cancelled
        {
            self.set_ruler(previous, cx);
        }
    }

    pub fn update_symmetry(&mut self, change: impl FnOnce(&mut Symmetry), cx: &mut Context<Self>) {
        let Some(document) = self.document.clone() else {
            return;
        };
        let mut ruler = match self.ruler(cx) {
            Some(ruler) => ruler,
            None => Symmetry {
                center: anchor_point(document.read(cx), SymmetryAnchor::Canvas).unwrap_or_default(),
                ..Symmetry::default()
            },
        };
        change(&mut ruler);
        if !ruler.center.x.is_finite() || !ruler.center.y.is_finite() || !ruler.angle.is_finite() {
            return;
        }
        self.set_ruler(Some(ruler), cx);
    }

    pub fn place_symmetry(&mut self, anchor: SymmetryAnchor, cx: &mut Context<Self>) {
        let Some(document) = self.document.clone() else {
            return;
        };
        let Some(center) = anchor_point(document.read(cx), anchor) else {
            return;
        };
        self.update_symmetry(|ruler| ruler.center = center, cx);
    }

    pub fn remove_symmetry(&mut self, cx: &mut Context<Self>) {
        self.set_ruler(None, cx);
    }

    pub fn set_symmetry_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if let Some(document) = self.document.clone() {
            edit_document(&document, cx, |document| document.set_symmetry_enabled(enabled));
        }
        self.sync_symmetry(cx);
        cx.notify();
    }

    fn sync_symmetry(&mut self, cx: &mut Context<Self>) {
        let (ruler, enabled) = match &self.document {
            Some(document) => {
                let document = document.read(cx);
                (document.symmetry(), document.is_symmetry_enabled())
            }
            None => (None, true),
        };
        if ActiveCanvas::symmetry(cx) == (ruler, enabled) {
            return;
        }
        cx.update_global(|active: &mut ActiveCanvas, _| {
            active.symmetry = ruler;
            active.symmetry_enabled = enabled;
        });
    }

    pub(super) fn paint_symmetry(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_symmetry(cx);
        let Some(ruler) = self.ruler(cx) else {
            return;
        };
        let Some(document) = &self.document else {
            return;
        };
        let enabled = document.read(cx).is_symmetry_enabled();
        let editing = cx.global::<ToolManager>().effective() == ToolKind::Symmetry;
        let scale_factor = window.scale_factor();
        let Some(center) = self.to_screen(ruler.center.x, ruler.center.y) else {
            return;
        };
        let diagonal = f32::from(bounds.size.width).hypot(f32::from(bounds.size.height)) as f64;
        let reach = diagonal * 2. / self.zoom as f64;
        let logical = |point: Point<f32>| gpui::point(px(point.x / scale_factor), px(point.y / scale_factor));
        let color = if enabled {
            hsla(190. / 360., 0.9, 0.55, 1.)
        } else {
            hsla(0., 0., 0.6, 0.8)
        };
        let rays: Vec<(f64, Point<f32>)> = ruler
            .line_angles()
            .into_iter()
            .filter_map(|angle| {
                let (sin, cos) = sin_cos_degrees(angle);
                let end = self.to_screen(ruler.center.x + cos * reach, ruler.center.y + sin * reach)?;
                Some((angle, end))
            })
            .collect();
        let handles: Vec<Point<f32>> = if editing {
            ruler
                .line_angles()
                .into_iter()
                .filter_map(|angle| self.handle_point(&ruler, angle))
                .collect()
        } else {
            Vec::new()
        };
        window.with_content_mask(Some(ContentMask { bounds, ..Default::default() }), |window| {
            for (width, paint) in [(3., black().opacity(0.5)), (1., color)] {
                for (index, (_, end)) in rays.iter().enumerate() {
                    let mut builder = PathBuilder::stroke(px(if index == 0 && editing { width + 1. } else { width }));
                    builder.move_to(logical(center));
                    builder.line_to(logical(*end));
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, paint);
                    }
                }
            }
            let square = |window: &mut Window, at: Point<f32>, half: f32| {
                let x = (at.x - half).round();
                let y = (at.y - half).round();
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
            };
            square(window, center, (if editing { 6. } else { 3. }) * scale_factor);
            for handle in &handles {
                square(window, *handle, 4. * scale_factor);
            }
        });
    }
}
