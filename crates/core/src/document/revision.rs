use std::{collections::HashMap, num::NonZeroU32, sync::Arc};

use serde::{Deserialize, Serialize};

use super::{Document, DocumentEvent};
use crate::{
    color_space::ColorSpace,
    tile_store::{TileHash, TilePixels},
    layer::{
        Group, Layer, LayerId, LayerKind, LayerMask,
        adjustment::Adjustment,
        blend::BlendMode,
        effects::LayerEffects,
        raster::{AnyRaster, RASTER_TILE_PIXEL_COUNT, Raster, RasterCel, RasterSpan, RasterTile},
    },
    operation::{OperationKind, Participant, StrokeSample},
    pixel::{Bgra8, Bgra16, Color, Depth, Pixel},
    space::{DocumentSize, DocumentVector, TileGridPoint},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Revision {
    pub title: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "ColorSpace::is_srgb")]
    pub color_space: ColorSpace,
    pub frame_count: u32,
    pub next_sequence: Vec<(u32, u32)>,
    pub root: Vec<u64>,
    pub layers: Vec<RevisionLayer>,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub history: RevisionHistory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ppi: Option<f64>,
    #[serde(default, skip_serializing_if = "Depth::is_eight")]
    pub depth: Depth,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct RevisionHistory {
    pub authors: Vec<RevisionAuthor>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RevisionAuthor {
    pub participant: u32,
    pub next_action: u32,
    pub actions: Vec<RevisionAction>,
    pub redo: Vec<u32>,
    pub open: Option<RevisionOpen>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RevisionAction {
    pub id: u32,
    pub first: u64,
    pub state: RevisionState,
    #[serde(default)]
    pub keys: Vec<RevisionKey>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RevisionKey {
    Document,
    Place(u64),
    Children(Option<u64>),
    Content(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RevisionState {
    Done,
    Undone,
    Gone,
    Cancelled,
}

impl RevisionState {
    pub fn is_applied(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RevisionOpen {
    pub action: u32,
    pub begin: Option<OperationKind>,
    pub samples: Vec<StrokeSample>,
    pub created: Option<RevisionCreated>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RevisionCreated {
    pub layer: u64,
    pub frame: u32,
    pub start: u32,
    pub inserted: u32,
    pub lengths: Vec<u32>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RevisionMask {
    pub outside: u8,
    pub enabled: bool,
    pub offset: [i32; 2],
    pub tiles: Vec<(i32, i32, RevisionTile)>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RevisionLayer {
    pub id: u64,
    pub name: String,
    pub visible: bool,
    pub locked: bool,
    pub opacity: u8,
    pub blend: BlendMode,
    pub clipped: bool,
    pub kind: RevisionKind,
    #[serde(default)]
    pub mask: Option<RevisionMask>,
    #[serde(default, skip_serializing_if = "LayerEffects::is_empty")]
    pub effects: LayerEffects,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RevisionKind {
    Raster { spans: Vec<RevisionSpan> },
    Raster16 { spans: Vec<RevisionSpan<[u16; 4]>> },
    Group { pass_through: bool, children: Vec<u64> },
    Solid { color: [u8; 4] },
    Adjustment { adjustment: Adjustment },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RevisionSpan<C = [u8; 4]> {
    pub length: u32,
    pub cel: Option<RevisionCel<C>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RevisionCel<C = [u8; 4]> {
    pub offset: [i32; 2],
    pub tiles: Vec<(i32, i32, RevisionTile<C>)>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RevisionTile<C = [u8; 4]> {
    Hash(String),
    Color(C),
}

impl TileHash {
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        if hex.len() != 64 {
            return None;
        }
        let mut bytes = [0; 32];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(hex.get(index * 2..index * 2 + 2)?, 16).ok()?;
        }
        Some(Self(bytes))
    }
}

pub fn tile_bytes(pixels: &TilePixels) -> Vec<u8> {
    match pixels {
        TilePixels::Eight(pixels) => Bgra8::as_bytes(&pixels[..]).to_vec(),
        TilePixels::Sixteen(pixels) => pixels
            .iter()
            .flat_map(|pixel| [pixel.b, pixel.g, pixel.r, pixel.a])
            .flat_map(u16::to_le_bytes)
            .collect(),
    }
}

pub fn tile_from_bytes(bytes: &[u8]) -> Option<TilePixels> {
    if bytes.len() == RASTER_TILE_PIXEL_COUNT * 8 {
        let mut pixels = Box::new([Bgra16::TRANSPARENT; RASTER_TILE_PIXEL_COUNT]);
        for (pixel, chunk) in pixels.iter_mut().zip(bytes.chunks_exact(8)) {
            let channel = |index: usize| u16::from_le_bytes([chunk[index * 2], chunk[index * 2 + 1]]);
            *pixel = Bgra16 {
                b: channel(0),
                g: channel(1),
                r: channel(2),
                a: channel(3),
            };
        }
        return Some(TilePixels::Sixteen(Arc::from(pixels)));
    }
    if bytes.len() != RASTER_TILE_PIXEL_COUNT * 4 {
        return None;
    }
    let mut pixels = Box::new([Bgra8 { b: 0, g: 0, r: 0, a: 0 }; RASTER_TILE_PIXEL_COUNT]);
    for (pixel, chunk) in pixels.iter_mut().zip(bytes.chunks_exact(4)) {
        *pixel = Bgra8 {
            b: chunk[0],
            g: chunk[1],
            r: chunk[2],
            a: chunk[3],
        };
    }
    Some(TilePixels::Eight(Arc::from(pixels)))
}

fn wide_bytes(color: Bgra16) -> [u16; 4] {
    [color.b, color.g, color.r, color.a]
}

fn wide_from(channels: [u16; 4]) -> Bgra16 {
    Bgra16 {
        b: channels[0],
        g: channels[1],
        r: channels[2],
        a: channels[3],
    }
}

fn span_hashes<C>(spans: &[RevisionSpan<C>]) -> impl Iterator<Item = &String> {
    spans
        .iter()
        .filter_map(|span| span.cel.as_ref())
        .flat_map(|cel| &cel.tiles)
        .filter_map(|(_, _, tile)| match tile {
            RevisionTile::Hash(hex) => Some(hex),
            RevisionTile::Color(_) => None,
        })
}

fn save_spans<P: Color, C>(
    raster: &Raster<P>,
    tiles: &mut HashMap<TileHash, TilePixels>,
    color: fn(P) -> C,
) -> Vec<RevisionSpan<C>> {
    raster
        .spans()
        .iter()
        .map(|span| RevisionSpan {
            length: span.length().get(),
            cel: span.cel().map(|cel| {
                let mut points: Vec<_> = cel.tile_points().collect();
                points.sort_by_key(|point| (point.y, point.x));
                RevisionCel {
                    offset: [cel.offset().x, cel.offset().y],
                    tiles: points
                        .into_iter()
                        .filter_map(|point| {
                            let tile = match cel.tile(point)? {
                                RasterTile::Uniform(pixel) => RevisionTile::Color(color(*pixel)),
                                RasterTile::Pixels(pixels) => {
                                    let pixels = P::tile_pixels(pixels.clone());
                                    let hash = TileHash::of(&pixels);
                                    tiles.entry(hash).or_insert(pixels);
                                    RevisionTile::Hash(hash.to_hex())
                                }
                            };
                            Some((point.x, point.y, tile))
                        })
                        .collect(),
                }
            }),
        })
        .collect()
}

fn load_spans<P: Color, C: Copy>(
    spans: &[RevisionSpan<C>],
    tiles: &HashMap<TileHash, TilePixels>,
    store: &mut crate::tile_store::TileStore,
    color: impl Fn(C) -> Option<P>,
) -> Option<Raster<P>> {
    let mut built = Vec::with_capacity(spans.len());
    for span in spans {
        let cel = match &span.cel {
            Some(cel) => {
                let mut raster = RasterCel::new();
                raster.set_offset(DocumentVector::new(cel.offset[0], cel.offset[1]));
                for (x, y, tile) in &cel.tiles {
                    let tile = match tile {
                        RevisionTile::Color(value) => RasterTile::Uniform(color(*value)?),
                        RevisionTile::Hash(hex) => {
                            let hash = TileHash::from_hex(hex)?;
                            let pixels = P::from_tile_pixels(tiles.get(&hash)?)?;
                            store.put(P::tile_pixels(pixels.clone()));
                            RasterTile::Pixels(pixels)
                        }
                    };
                    raster.set_tile(TileGridPoint::new(*x, *y), tile);
                }
                Some(raster)
            }
            None => None,
        };
        built.push(RasterSpan::new(NonZeroU32::new(span.length)?, cel));
    }
    Some(Raster::new(built))
}

fn load_raster<P: Color>(
    kind: &RevisionKind,
    tiles: &HashMap<TileHash, TilePixels>,
    store: &mut crate::tile_store::TileStore,
) -> Option<AnyRaster> {
    let raster = match kind {
        RevisionKind::Raster { spans } => load_spans(spans, tiles, store, |color| Some(P::from_bgra8(color_from(color))))?,
        RevisionKind::Raster16 { spans } => load_spans(spans, tiles, store, |color| P::from_wide(wide_from(color)))?,
        _ => return None,
    };
    Some(P::wrap(raster))
}

fn color_bytes(color: Bgra8) -> [u8; 4] {
    [color.b, color.g, color.r, color.a]
}

fn color_from(bytes: [u8; 4]) -> Bgra8 {
    Bgra8 {
        b: bytes[0],
        g: bytes[1],
        r: bytes[2],
        a: bytes[3],
    }
}

impl Revision {
    pub fn tile_hashes(&self) -> Vec<TileHash> {
        let mut hashes: Vec<TileHash> = self
            .layers
            .iter()
            .flat_map(|layer| -> Box<dyn Iterator<Item = &String>> {
                match &layer.kind {
                    RevisionKind::Raster { spans } => Box::new(span_hashes(spans)),
                    RevisionKind::Raster16 { spans } => Box::new(span_hashes(spans)),
                    _ => Box::new(std::iter::empty()),
                }
            })
            .chain(
                self.layers
                    .iter()
                    .filter_map(|layer| layer.mask.as_ref())
                    .flat_map(|mask| &mask.tiles)
                    .filter_map(|(_, _, tile)| match tile {
                        RevisionTile::Hash(hex) => Some(hex),
                        RevisionTile::Color(_) => None,
                    }),
            )
            .filter_map(|hex| TileHash::from_hex(hex))
            .collect();
        hashes.sort();
        hashes.dedup();
        hashes
    }
}

impl Document {
    pub fn revision(&self) -> (Revision, Vec<(TileHash, TilePixels)>) {
        let mut tiles: HashMap<TileHash, TilePixels> = HashMap::new();
        let mut ids: Vec<_> = self.layers.keys().copied().collect();
        ids.sort();
        let layers = ids
            .into_iter()
            .map(|id| {
                let layer = &self.layers[&id];
                let kind = match layer.kind() {
                    LayerKind::Raster(AnyRaster::Eight(raster)) => RevisionKind::Raster {
                        spans: save_spans(raster, &mut tiles, color_bytes),
                    },
                    LayerKind::Raster(AnyRaster::Sixteen(raster)) => RevisionKind::Raster16 {
                        spans: save_spans(raster, &mut tiles, wide_bytes),
                    },
                    LayerKind::Group(group) => RevisionKind::Group {
                        pass_through: group.is_pass_through(),
                        children: group.children().iter().map(|child| child.0).collect(),
                    },
                    LayerKind::Solid(color) => RevisionKind::Solid {
                        color: color_bytes(*color),
                    },
                    LayerKind::Adjustment(adjustment) => RevisionKind::Adjustment {
                        adjustment: adjustment.settings().clone(),
                    },
                };
                let mask = layer.mask().map(|mask| {
                    let cel = mask.cel();
                    let mut points: Vec<_> = cel.tile_points().collect();
                    points.sort_by_key(|point| (point.y, point.x));
                    RevisionMask {
                        outside: mask.outside(),
                        enabled: mask.is_enabled(),
                        offset: [cel.offset().x, cel.offset().y],
                        tiles: points
                            .into_iter()
                            .filter_map(|point| {
                                let tile = match cel.tile(point)? {
                                    RasterTile::Uniform(value) => RevisionTile::Color([*value; 4]),
                                    RasterTile::Pixels(values) => {
                                        let pixels: TilePixels = Arc::new(values.map(|value| Bgra8 {
                                            b: value,
                                            g: value,
                                            r: value,
                                            a: value,
                                        }))
                                        .into();
                                        let hash = TileHash::of(&pixels);
                                        tiles.entry(hash).or_insert(pixels);
                                        RevisionTile::Hash(hash.to_hex())
                                    }
                                };
                                Some((point.x, point.y, tile))
                            })
                            .collect(),
                    }
                });
                RevisionLayer {
                    id: id.0,
                    name: layer.name().to_string(),
                    visible: layer.is_visible(),
                    locked: layer.is_locked(),
                    opacity: layer.opacity(),
                    blend: layer.blend_mode(),
                    clipped: layer.is_clipped(),
                    kind,
                    mask,
                    effects: layer.effects().cloned().unwrap_or_default(),
                }
            })
            .collect();
        let mut next_sequence: Vec<_> = self
            .next_sequence
            .iter()
            .map(|(participant, next)| (participant.0, *next))
            .collect();
        next_sequence.sort();
        let mut tiles: Vec<_> = tiles.into_iter().collect();
        tiles.sort_by_key(|(hash, _)| *hash);
        (
            Revision {
                title: self.title.clone(),
                width: self.size.width,
                height: self.size.height,
                color_space: self.color_space,
                frame_count: self.frame_count,
                next_sequence,
                root: self.root.iter().map(|id| id.0).collect(),
                layers,
                seq: self.confirmed_seq(),
                history: self.export_history(),
                ppi: (self.ppi != super::DEFAULT_PPI).then_some(self.ppi),
                depth: self.depth,
            },
            tiles,
        )
    }

    pub fn from_revision(
        revision: &Revision,
        tiles: &HashMap<TileHash, TilePixels>,
        participant: Participant,
    ) -> Option<Self> {
        if revision.width == 0 || revision.height == 0 || revision.frame_count == 0 {
            return None;
        }
        let mut document = Self::new(
            revision.title.clone(),
            DocumentSize::new(revision.width, revision.height),
        );
        document.participant = participant;
        document.color_space = revision.color_space;
        document.set_depth(revision.depth);
        if let Some(ppi) = revision.ppi.filter(|ppi| ppi.is_finite() && *ppi > 0.) {
            document.ppi = ppi;
        }
        document.frame_count = revision.frame_count;
        document.next_sequence = revision
            .next_sequence
            .iter()
            .map(|(participant, next)| (Participant(*participant), *next))
            .collect();
        document.root = revision.root.iter().map(|id| LayerId(*id)).collect();
        for entry in &revision.layers {
            let kind = match &entry.kind {
                RevisionKind::Raster { .. } | RevisionKind::Raster16 { .. } => LayerKind::Raster(by_depth!(
                    revision.depth,
                    load_raster::<P>(&entry.kind, tiles, &mut document.tile_store)
                )?),
                RevisionKind::Group {
                    pass_through,
                    children,
                } => {
                    let mut group = Group::new();
                    group.set_pass_through(*pass_through);
                    group
                        .children_mut()
                        .extend(children.iter().map(|id| LayerId(*id)));
                    LayerKind::Group(group)
                }
                RevisionKind::Solid { color } => LayerKind::Solid(color_from(*color)),
                RevisionKind::Adjustment { adjustment } => {
                    LayerKind::Adjustment(crate::layer::adjustment::AdjustmentLayer::new(adjustment.clone()))
                }
            };
            let mut layer = Layer::new(entry.name.clone(), kind);
            layer.set_visible(entry.visible);
            layer.set_locked(entry.locked);
            layer.set_opacity(entry.opacity);
            layer.set_blend_mode(entry.blend);
            layer.set_clipped(entry.clipped);
            layer.set_effects(entry.effects.clone());
            if let Some(saved) = &entry.mask {
                let mut mask = LayerMask::new(saved.outside);
                mask.set_enabled(saved.enabled);
                mask.set_offset(DocumentVector::new(saved.offset[0], saved.offset[1]));
                for (x, y, tile) in &saved.tiles {
                    let tile = match tile {
                        RevisionTile::Color(color) => RasterTile::Uniform(color[3]),
                        RevisionTile::Hash(hex) => {
                            let pixels = Bgra8::from_tile_pixels(tiles.get(&TileHash::from_hex(hex)?)?)?;
                            RasterTile::Pixels(Arc::new(pixels.map(|pixel| pixel.a)))
                        }
                    };
                    mask.cel_mut().set_tile(TileGridPoint::new(*x, *y), tile);
                }
                layer.replace_mask(Some(mask));
            }
            document.layers.insert(LayerId(entry.id), layer);
        }
        let ids: Vec<_> = document.layers.keys().copied().collect();
        for id in ids {
            document.mark_layer_dirty(id);
        }
        let active = document.automatic_layer(None);
        document.change_active_layer(active);
        document.push_event(DocumentEvent::LayersChanged);
        document.import_history(&revision.history, revision.seq);
        document.capture_base();
        Some(document)
    }
}
