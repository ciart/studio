use std::{collections::HashMap, sync::Arc};

use super::{Compositor, PROJECTION_TILE_PIXEL_COUNT, PROJECTION_TILE_SIZE, ProjectionTilePixels, composite_buffer, position};
use crate::{
    layer::{
        Layer, LayerId,
        blend::{BlendMode, multiply_opacity},
        effects::{
            BLOCK_TILES, EffectKind, EffectState, GlowSource, Planes, StrokePosition,
            coverage::{self, Plane},
            fixed_offset, shadow_radii,
        },
    },
    pixel::{Bgra8, Color, Pixel},
    space::ProjectionTilePoint,
};

const TILE: i32 = PROJECTION_TILE_SIZE as i32;
const BLOCK: i32 = TILE * BLOCK_TILES;
const BLOCK_AREA: usize = (BLOCK * BLOCK) as usize;

struct AlphaSource<'c, 'a, P> {
    compositor: &'c Compositor<'a, P>,
    id: LayerId,
    layer: &'c Layer,
    tiles: HashMap<(i32, i32), Option<Box<[u8; PROJECTION_TILE_PIXEL_COUNT]>>>,
}

impl<P: Color> AlphaSource<'_, '_, P> {
    fn tile(&mut self, x: i32, y: i32) -> Option<&[u8; PROJECTION_TILE_PIXEL_COUNT]> {
        let (compositor, id, layer) = (self.compositor, self.id, self.layer);
        self.tiles
            .entry((x, y))
            .or_insert_with(|| {
                let mut pixels = Box::new([P::TRANSPARENT; PROJECTION_TILE_PIXEL_COUNT]);
                compositor.draw(
                    id,
                    layer,
                    ProjectionTilePoint::new(x, y),
                    &mut pixels,
                    BlendMode::Normal,
                    255,
                    false,
                    true,
                );
                if pixels.iter().all(Pixel::is_transparent) {
                    return None;
                }
                let mut alpha = Box::new([0u8; PROJECTION_TILE_PIXEL_COUNT]);
                for (target, pixel) in alpha.iter_mut().zip(pixels.iter()) {
                    *target = pixel.alpha8();
                }
                Some(alpha)
            })
            .as_deref()
    }

    fn window(&mut self, x: i32, y: i32, width: usize, height: usize) -> Option<Plane<u8>> {
        let mut plane = Plane::new(x, y, width, height);
        let mut any = false;
        let (right, bottom) = (x + width as i32, y + height as i32);
        for tile_y in y.div_euclid(TILE)..=(bottom - 1).div_euclid(TILE) {
            for tile_x in x.div_euclid(TILE)..=(right - 1).div_euclid(TILE) {
                let Some(tile) = self.tile(tile_x, tile_y) else {
                    continue;
                };
                any = true;
                let x0 = x.max(tile_x * TILE);
                let x1 = right.min(tile_x * TILE + TILE);
                for row in y.max(tile_y * TILE)..bottom.min(tile_y * TILE + TILE) {
                    let source = ((row - tile_y * TILE) * TILE + x0 - tile_x * TILE) as usize;
                    let target = (row - y) as usize * width + (x0 - x) as usize;
                    let count = (x1 - x0) as usize;
                    plane.values[target..target + count].copy_from_slice(&tile[source..source + count]);
                }
            }
        }
        any.then_some(plane)
    }
}

fn whole(fixed: i32) -> i32 {
    (fixed + 255) >> 8
}

fn grow_window<P: Color>(source: &mut AlphaSource<P>, origin: (i32, i32), shift: (i32, i32), margin: i32) -> Option<Plane<u8>> {
    let left = origin.0 - whole(shift.0) - margin;
    let top = origin.1 - whole(shift.1) - margin;
    let right = origin.0 + BLOCK - (shift.0 >> 8) + margin;
    let bottom = origin.1 + BLOCK - (shift.1 >> 8) + margin;
    source.window(left, top, (right - left) as usize, (bottom - top) as usize)
}

fn to_plane(values: impl Iterator<Item = u32>) -> Option<Vec<u8>> {
    let plane: Vec<u8> = values.map(coverage::to_byte).collect();
    plane.iter().any(|value| *value != 0).then_some(plane)
}

fn cast<P: Color>(
    source: &mut AlphaSource<P>,
    origin: (i32, i32),
    size: u16,
    spread: u8,
    shift: (i32, i32),
    level: u32,
    inverted: bool,
) -> Option<Plane<u16>> {
    let (grow, radii) = shadow_radii(size, spread, level);
    let margin = whole(grow) + radii.iter().sum::<i32>() + 2;
    let window = grow_window(source, origin, shift, margin);
    let mut window = match (window, inverted) {
        (Some(window), _) => window,
        (None, false) => return None,
        (None, true) => {
            let left = origin.0 - whole(shift.0) - margin;
            let top = origin.1 - whole(shift.1) - margin;
            let right = origin.0 + BLOCK - (shift.0 >> 8) + margin;
            let bottom = origin.1 + BLOCK - (shift.1 >> 8) + margin;
            Plane::new(left, top, (right - left) as usize, (bottom - top) as usize)
        }
    };
    if inverted {
        for value in &mut window.values {
            *value = 255 - *value;
        }
    }
    let mut widened = coverage::widen(&window, grow);
    coverage::blur(&mut widened, radii);
    Some(widened)
}

fn sampled(plane: &Plane<u16>, origin: (i32, i32), shift: (i32, i32), map: impl Fn(u32) -> u32) -> Option<Vec<u8>> {
    to_plane((0..BLOCK_AREA).map(|index| {
        let x = origin.0 + (index as i32 % BLOCK);
        let y = origin.1 + (index as i32 / BLOCK);
        map(coverage::sample(plane, x, y, shift))
    }))
}

impl<'a, P: Color> Compositor<'a, P> {
    pub(super) fn draw_layer(
        &self,
        id: LayerId,
        layer: &Layer,
        point: ProjectionTilePoint,
        pixels: &mut ProjectionTilePixels<P>,
        mode: BlendMode,
        opacity: u8,
        clip: bool,
        isolated: bool,
    ) {
        match layer.active_effects() {
            Some(state) => self.draw_styled(id, layer, state, &[], point, pixels, mode, opacity, clip),
            None => {
                let opacity = multiply_opacity(opacity, layer.fill_opacity());
                self.draw(id, layer, point, pixels, mode, opacity, clip, isolated);
            }
        }
    }

    pub(super) fn draw_styled(
        &self,
        id: LayerId,
        layer: &Layer,
        state: &EffectState,
        clipped: &[(LayerId, &Layer)],
        point: ProjectionTilePoint,
        pixels: &mut ProjectionTilePixels<P>,
        mode: BlendMode,
        opacity: u8,
        clip: bool,
    ) {
        let mut source = Box::new([P::TRANSPARENT; PROJECTION_TILE_PIXEL_COUNT]);
        self.draw(id, layer, point, &mut source, BlendMode::Normal, 255, false, true);
        for (clipped_id, clipped_layer) in clipped {
            self.draw_layer(
                *clipped_id,
                clipped_layer,
                point,
                &mut source,
                clipped_layer.blend_mode(),
                clipped_layer.opacity(),
                true,
                true,
            );
        }
        let planes = self.effect_planes(id, layer, state, point);
        self.composite_styled(state, &planes, &source, point, pixels, mode, opacity, clip);
    }

    fn effect_planes(&self, id: LayerId, layer: &Layer, state: &EffectState, point: ProjectionTilePoint) -> Arc<Planes> {
        let block = (point.x.div_euclid(BLOCK_TILES), point.y.div_euclid(BLOCK_TILES));
        let key = (self.level, block.0, block.1);
        let local = || self.planes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let cached = if self.is_live {
            state.cached(key)
        } else {
            local().get(&(id, key.0, key.1, key.2)).cloned()
        };
        if let Some(planes) = cached {
            return planes;
        }
        let planes = Arc::new(self.compute_planes(id, layer, state, block));
        if self.is_live {
            state.store(key, planes.clone());
        } else {
            local().insert((id, key.0, key.1, key.2), planes.clone());
        }
        planes
    }

    fn compute_planes(&self, id: LayerId, layer: &Layer, state: &EffectState, block: (i32, i32)) -> Planes {
        let mut source = AlphaSource {
            compositor: self,
            id,
            layer,
            tiles: HashMap::new(),
        };
        let origin = (block.0 * BLOCK, block.1 * BLOCK);
        let level = self.level;
        let planes = state
            .settings()
            .effects
            .iter()
            .map(|effect| {
                if !effect.is_active() {
                    return None;
                }
                match &effect.kind {
                    EffectKind::Stroke(stroke) => {
                        let size = ((stroke.size.min(crate::layer::effects::MAX_SIZE) as i32) << 8) >> level;
                        if size <= 0 {
                            return None;
                        }
                        let (low, high) = match stroke.position {
                            StrokePosition::Outside => (0, size),
                            StrokePosition::Inside => (-size, 0),
                            StrokePosition::Center => (-size / 2, size - size / 2),
                        };
                        let margin = whole(size) + 2;
                        let window = grow_window(&mut source, origin, (0, 0), margin)?;
                        let distance = coverage::signed_distance(&window);
                        let mut plane = vec![0u8; BLOCK_AREA * 2];
                        let mut any = false;
                        for index in 0..BLOCK_AREA {
                            let x = (index as i32 % BLOCK) + margin;
                            let y = (index as i32 / BLOCK) + margin;
                            let d = distance[y as usize * window.width + x as usize];
                            let total = coverage::band(d, low, high);
                            let inside = match stroke.position {
                                StrokePosition::Outside => 0,
                                StrokePosition::Inside => total,
                                StrokePosition::Center => {
                                    let within = coverage::band(d, low, 0) as u64;
                                    let beyond = coverage::band(d, 0, high) as u64;
                                    if within + beyond == 0 {
                                        0
                                    } else {
                                        (total as u64 * within / (within + beyond)) as u32
                                    }
                                }
                            };
                            let byte = |value: u32| ((value as u64 * 255 + 32768) >> 16) as u8;
                            plane[index] = byte(total);
                            plane[BLOCK_AREA + index] = byte(inside).min(plane[index]);
                            any |= plane[index] != 0;
                        }
                        any.then_some(plane)
                    }
                    EffectKind::DropShadow(shadow) => {
                        let shift = fixed_offset(shadow, level);
                        let cast = cast(&mut source, origin, shadow.size, shadow.spread, shift, level, false)?;
                        sampled(&cast, origin, shift, |value| value)
                    }
                    EffectKind::OuterGlow(glow) => {
                        let cast = cast(&mut source, origin, glow.size, glow.spread, (0, 0), level, false)?;
                        sampled(&cast, origin, (0, 0), |value| coverage::gain(value, glow.range))
                    }
                    EffectKind::InnerShadow(shadow) => {
                        let shift = fixed_offset(shadow, level);
                        let cast = cast(&mut source, origin, shadow.size, shadow.spread, shift, level, true)?;
                        sampled(&cast, origin, shift, |value| value)
                    }
                    EffectKind::InnerGlow(glow) => {
                        let cast = cast(&mut source, origin, glow.size, glow.spread, (0, 0), level, true)?;
                        let center = glow.source == GlowSource::Center;
                        sampled(&cast, origin, (0, 0), |value| {
                            let value = coverage::gain(value, glow.range);
                            if center { 65535 - value } else { value }
                        })
                    }
                    EffectKind::ColorOverlay(_) | EffectKind::GradientOverlay(_) => None,
                }
            })
            .collect();
        Planes { planes }
    }

    fn composite_styled(
        &self,
        state: &EffectState,
        planes: &Planes,
        source: &ProjectionTilePixels<P>,
        point: ProjectionTilePoint,
        pixels: &mut ProjectionTilePixels<P>,
        mode: BlendMode,
        opacity: u8,
        clip: bool,
    ) {
        let settings = state.settings();
        let local_x = (point.x.rem_euclid(BLOCK_TILES) * TILE) as usize;
        let local_y = (point.y.rem_euclid(BLOCK_TILES) * TILE) as usize;
        let at = |index: usize| (local_y + index / PROJECTION_TILE_SIZE) * BLOCK as usize + local_x + index % PROJECTION_TILE_SIZE;
        let plane = |effect: usize, offset: usize, index: usize| -> u8 {
            planes
                .planes
                .get(effect)
                .and_then(Option::as_ref)
                .map_or(0, |plane| plane[offset + at(index)])
        };
        let solid = |color: [u8; 3], a: u8| {
            P::from_bgra8(Bgra8 {
                b: color[2],
                g: color[1],
                r: color[0],
                a,
            })
        };
        let active: Vec<(usize, &crate::layer::effects::Effect)> = settings
            .effects
            .iter()
            .enumerate()
            .filter(|(_, effect)| effect.is_active())
            .collect();
        let strokes: Vec<usize> = active
            .iter()
            .filter(|(_, effect)| matches!(effect.kind, EffectKind::Stroke(_)))
            .map(|(index, _)| *index)
            .collect();
        let paint = multiply_opacity(settings.fill_opacity, opacity);
        let mut knock = [0u8; PROJECTION_TILE_PIXEL_COUNT];
        for (index, value) in knock.iter_mut().enumerate() {
            let silhouette = source[index].alpha8();
            let mut shape = silhouette;
            for stroke in &strokes {
                let band = plane(*stroke, 0, index);
                shape = shape.saturating_add(band - multiply_opacity(band, shape));
            }
            let remaining = 255 - multiply_opacity(silhouette, paint) as u32;
            *value = if remaining == 0 {
                255
            } else {
                255 - ((255 - shape as u32) * 255 / remaining).min(255) as u8
            };
        }
        for pass in [0, 1] {
            for (effect_index, effect) in &active {
                let (color, knocks_out) = match (&effect.kind, pass) {
                    (EffectKind::DropShadow(shadow), 0) => (shadow.color, shadow.knocks_out),
                    (EffectKind::OuterGlow(glow), 1) => (glow.color, true),
                    _ => continue,
                };
                let amount = multiply_opacity(effect.opacity, opacity);
                for (index, pixel) in pixels.iter_mut().enumerate() {
                    let mut value = plane(*effect_index, 0, index);
                    if knocks_out {
                        value = multiply_opacity(value, 255 - knock[index]);
                    }
                    if value == 0 {
                        continue;
                    }
                    *pixel = P::blend(effect.blend_mode, *pixel, solid(color, value), amount, clip, position(point, index));
                }
            }
        }
        let mut styled = Box::new(*source);
        let fill = settings.fill_opacity;
        if fill < 255 {
            for pixel in styled.iter_mut() {
                *pixel = pixel.masked(fill);
            }
        }
        let document = [0, 0, self.document.size().width as i32, self.document.size().height as i32];
        let scale = (1u32 << self.level) as f64;
        for pass in 0..5 {
            for (effect_index, effect) in &active {
                let matches = matches!(
                    (&effect.kind, pass),
                    (EffectKind::GradientOverlay(_), 0)
                        | (EffectKind::ColorOverlay(_), 1)
                        | (EffectKind::InnerGlow(_), 2)
                        | (EffectKind::InnerShadow(_), 3)
                        | (EffectKind::Stroke(_), 4)
                );
                if !matches {
                    continue;
                }
                let geometry = state.gradient(*effect_index).map(|table| table.geometry(document));
                for (index, pixel) in styled.iter_mut().enumerate() {
                    let region = source[index].alpha8();
                    let above = match &effect.kind {
                        EffectKind::GradientOverlay(_) => {
                            if region == 0 {
                                continue;
                            }
                            let Some(geometry) = &geometry else {
                                continue;
                            };
                            let (x, y) = position(point, index);
                            let color = geometry.color((x as f64 + 0.5) * scale, (y as f64 + 0.5) * scale);
                            P::from_bgra8(Bgra8 {
                                a: multiply_opacity(color.a, region),
                                ..color
                            })
                        }
                        EffectKind::ColorOverlay(color) => solid(*color, region),
                        EffectKind::InnerGlow(glow) => solid(glow.color, multiply_opacity(plane(*effect_index, 0, index), region)),
                        EffectKind::InnerShadow(shadow) => {
                            solid(shadow.color, multiply_opacity(plane(*effect_index, 0, index), region))
                        }
                        EffectKind::Stroke(stroke) => solid(stroke.color, plane(*effect_index, BLOCK_AREA, index)),
                        _ => continue,
                    };
                    if above.is_transparent() {
                        continue;
                    }
                    *pixel = P::blend(effect.blend_mode, *pixel, above, effect.opacity, false, position(point, index));
                }
            }
        }
        for stroke_index in &strokes {
            let effect = &settings.effects[*stroke_index];
            let EffectKind::Stroke(stroke) = &effect.kind else {
                continue;
            };
            let amount = multiply_opacity(effect.opacity, opacity);
            for (index, pixel) in pixels.iter_mut().enumerate() {
                let total = plane(*stroke_index, 0, index);
                let inside = plane(*stroke_index, BLOCK_AREA, index);
                let outside = total - inside;
                if outside == 0 {
                    continue;
                }
                let covered = styled[index].alpha8();
                if covered == 255 {
                    continue;
                }
                let value = ((outside as u32 * 255 + (255 - covered as u32) / 2) / (255 - covered as u32)).min(255) as u8;
                *pixel = P::blend(effect.blend_mode, *pixel, solid(stroke.color, value), amount, clip, position(point, index));
            }
        }
        composite_buffer(&styled, point, pixels, mode, opacity, clip);
    }
}
