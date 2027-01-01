use std::{num::NonZeroU32, sync::Arc, time::Duration};

use studio_core::{
    brush::BrushSettings,
    document::Document,
    layer::{
        Group, Layer, LayerId, LayerKind,
        adjustment::{Adjustment, BrightnessContrast, Posterize, Threshold},
        blend::BlendMode,
        effects::{Effect, LayerEffects},
        raster::{AnyRaster, RASTER_TILE_PIXEL_COUNT, Raster, RasterCel, RasterSpan, RasterTile},
    },
    operation::{FillOperation, OperationKind, Participant, StrokeOperation, StrokeSample, TransformFilter, TransformOperation},
    pixel::{Bgra8, Bgra16, Color, Depth},
    projection::{PROJECTION_TILE_SIZE, ProjectionPixels},
    space::{DocumentPoint, DocumentSize, ProjectionTilePoint, TileGridPoint},
    stroke::StrokeColor,
};

const SIZE: u32 = 300;

fn noise(seed: u32, index: u32) -> u32 {
    let mut value = seed.wrapping_mul(0x9E37_79B1) ^ index.wrapping_mul(0x85EB_CA77);
    value ^= value >> 15;
    value = value.wrapping_mul(0x2C1B_3C6D);
    value ^ (value >> 12)
}

fn raster(seed: u32, depth: Depth) -> AnyRaster {
    let raster = raster8(seed);
    match depth {
        Depth::Eight => raster.into(),
        Depth::Sixteen => widen(&raster).into(),
    }
}

fn widen(raster: &Raster<Bgra8>) -> Raster<Bgra16> {
    let spans = raster
        .spans()
        .iter()
        .map(|span| {
            let cel = span.cel().map(|cel| {
                let mut wide = RasterCel::new();
                wide.set_offset(cel.offset());
                for point in cel.tile_points() {
                    let tile = match cel.tile(point) {
                        Some(RasterTile::Pixels(pixels)) => RasterTile::Pixels(Arc::new(pixels.map(Bgra16::from_bgra8))),
                        Some(RasterTile::Uniform(pixel)) => RasterTile::Uniform(Bgra16::from_bgra8(*pixel)),
                        None => continue,
                    };
                    wide.set_tile(point, tile);
                }
                wide
            });
            RasterSpan::new(span.length(), cel)
        })
        .collect();
    Raster::new(spans)
}

fn raster8(seed: u32) -> Raster<Bgra8> {
    let mut cel = RasterCel::new();
    for y in 0..3 {
        for x in 0..3 {
            let mut pixels = [Bgra8 { b: 0, g: 0, r: 0, a: 0 }; RASTER_TILE_PIXEL_COUNT];
            for (index, pixel) in pixels.iter_mut().enumerate() {
                let value = noise(seed + x * 7 + y * 13, index as u32);
                let a = (value >> 24) as u8;
                let premultiply = |channel: u32| ((channel & 0xff) * a as u32 / 255) as u8;
                *pixel = Bgra8 {
                    b: premultiply(value),
                    g: premultiply(value >> 8),
                    r: premultiply(value >> 16),
                    a,
                };
            }
            cel.set_tile(TileGridPoint::new(x as i32, y as i32), RasterTile::Pixels(Arc::new(pixels)));
        }
    }
    Raster::new(vec![RasterSpan::new(NonZeroU32::MIN, Some(cel))])
}

fn layer(name: &str, kind: LayerKind, blend: BlendMode, opacity: u8) -> Layer {
    let mut layer = Layer::new(name.into(), kind);
    layer.set_blend_mode(blend);
    layer.set_opacity(opacity);
    layer
}

fn digest(document: &mut Document) -> String {
    let mut hasher = blake3::Hasher::new();
    let tiles = (SIZE as usize).div_ceil(PROJECTION_TILE_SIZE) as i32;
    for level in 0..3 {
        let count = (tiles + (1 << level) - 1) >> level;
        for y in 0..count {
            for x in 0..count {
                if let Some(pixels) = document.reduced_tile(level, ProjectionTilePoint::new(x, y)) {
                    hasher.update(pixels.bytes());
                }
            }
        }
    }
    let (_, tiles) = document.revision();
    for (hash, _) in tiles {
        hasher.update(&hash.0);
    }
    hasher.finalize().to_hex().to_string()
}

fn stroke(document: &mut Document, layer: LayerId, color: StrokeColor, points: &[(f64, f64)]) {
    paint(document, layer, color, points, false);
}

fn paint(document: &mut Document, layer: LayerId, color: StrokeColor, points: &[(f64, f64)], mask: bool) {
    document.set_active_layer(layer);
    document.submit(OperationKind::Stroke(StrokeOperation::Begin {
        layer,
        frame: 0,
        brush: BrushSettings {
            size: 40.,
            hardness: 0.4,
            ..BrushSettings::default()
        },
        color,
        opacity: 200,
        selection: None,
        mask,
        symmetry: None,
    }));
    document.submit(OperationKind::Stroke(StrokeOperation::Samples(
        points
            .iter()
            .enumerate()
            .map(|(index, (x, y))| StrokeSample {
                position: DocumentPoint::new(*x, *y),
                pressure: 0.3 + index as f32 * 0.1,
            })
            .collect(),
    )));
    document.submit(OperationKind::Stroke(StrokeOperation::End));
}

fn build(depth: Depth) -> (Document, Vec<LayerId>) {
    let mut builder = Document::builder("golden".into(), DocumentSize::new(SIZE, SIZE));
    builder.set_depth(depth);
    let mut ids = Vec::new();
    ids.push(builder.add_layer(layer("base", LayerKind::Raster(raster(1, depth)), BlendMode::Normal, 255), None, 0).unwrap());
    for (index, mode) in BlendMode::ALL.iter().enumerate() {
        let kind = if index % 3 == 0 {
            LayerKind::Solid(Bgra8 { b: 40, g: 120, r: 220, a: 255 })
        } else {
            LayerKind::Raster(raster(index as u32 * 31, depth))
        };
        let opacity = 90 + (index as u8 * 5);
        let mut layer = layer(mode_name(*mode), kind, *mode, opacity);
        layer.set_clipped(index % 5 == 4);
        ids.push(builder.add_layer(layer, None, ids.len()).unwrap());
    }
    let adjustments = [
        Adjustment::Invert,
        Adjustment::Posterize(Posterize { levels: 5, ..Posterize::default() }),
        Adjustment::Threshold(Threshold { level: 140, ..Threshold::default() }),
        Adjustment::BrightnessContrast(BrightnessContrast { brightness: 30, contrast: 40, legacy: false }),
    ];
    for adjustment in Adjustment::defaults().into_iter().chain(adjustments) {
        let kind = LayerKind::Adjustment(studio_core::layer::adjustment::AdjustmentLayer::new(adjustment));
        ids.push(builder.add_layer(layer("adjust", kind, BlendMode::Normal, 128), None, ids.len()).unwrap());
    }
    let mut group = Group::new();
    group.set_pass_through(false);
    let group = builder.add_layer(layer("group", LayerKind::Group(group), BlendMode::Overlay, 220), None, ids.len()).unwrap();
    ids.push(group);
    ids.push(builder.add_layer(layer("inner", LayerKind::Raster(raster(555, depth)), BlendMode::Multiply, 255), Some(group), 0).unwrap());
    ids.push(builder.add_layer(layer("inner", LayerKind::Raster(raster(556, depth)), BlendMode::Screen, 200), Some(group), 1).unwrap());
    let mut top = layer("effects", LayerKind::Raster(raster(977, depth)), BlendMode::Normal, 255);
    top.set_effects(LayerEffects {
        enabled: true,
        fill_opacity: 160,
        effects: Effect::defaults(),
    });
    ids.push(builder.add_layer(top, None, ids.len()).unwrap());
    (builder.build(), ids)
}

fn mode_name(mode: BlendMode) -> &'static str {
    Box::leak(format!("{mode:?}").into_boxed_str())
}

fn settle(document: &mut Document) {
    let tiles = (SIZE as usize).div_ceil(PROJECTION_TILE_SIZE) as i32;
    document.focus_projection(0, ProjectionTilePoint::new(0, 0), ProjectionTilePoint::new(tiles, tiles));
    while document.work_projection(0, Duration::from_secs(1)) {}
}

fn edit(document: &mut Document, ids: &[LayerId]) {
    let painted = ids[1];
    stroke(document, painted, StrokeColor::Paint(Bgra8 { b: 10, g: 200, r: 90, a: 255 }), &[(20., 30.), (150., 90.), (260., 240.), (40., 280.)]);
    stroke(document, ids[2], StrokeColor::Erase, &[(200., 20.), (100., 200.)]);
    document.submit(OperationKind::Fill(FillOperation {
        layer: painted,
        frame: 0,
        seed: (5, 5),
        color: StrokeColor::Paint(Bgra8 { b: 200, g: 30, r: 30, a: 255 }),
        tolerance: 40,
        reference: Vec::new(),
        gap: 0,
        selection: None,
        symmetry: None,
    }));
    for filter in [TransformFilter::Bilinear, TransformFilter::Nearest] {
        document.submit(OperationKind::Transform(TransformOperation {
            layer: ids[4],
            frame: 0,
            selection: None,
            matrix: [0.9, 0.2, -0.15, 1.1, 12.5, -7.25],
            filter,
            symmetry: None,
        }));
    }
    let masked = ids[ids.len() - 2];
    document.submit(OperationKind::AddMask { layer: masked });
    document.set_editing_mask(true);
    paint(document, masked, StrokeColor::Erase, &[(30., 250.), (270., 60.)], true);
    document.set_editing_mask(false);
    document.submit(OperationKind::MergeDown { layer: ids[6], below: ids[5] });
}

#[test]
fn eight_bit_documents_render_as_before() {
    let (mut document, ids) = build(Depth::Eight);
    settle(&mut document);
    let initial = digest(&mut document);
    edit(&mut document, &ids);
    settle(&mut document);
    let edited = digest(&mut document);
    assert_eq!(
        [initial.as_str(), edited.as_str()],
        [
            "fd8708fa5647ffd902ac63c6fb3b3809b649d305b8296c550e01a2e8c49391d5",
            "8d94e6581a0fadd32eb57ecca04eebd8831287aacdfbac1b5378bc29a681f6a2",
        ],
    );
}

fn narrowed(document: &mut Document, point: ProjectionTilePoint) -> Vec<Bgra8> {
    match document.reduced_tile(0, point) {
        Some(ProjectionPixels::Eight(pixels)) => pixels.to_vec(),
        Some(ProjectionPixels::Sixteen(pixels)) => pixels.iter().map(|pixel| pixel.to_bgra8()).collect(),
        None => vec![Bgra8 { b: 0, g: 0, r: 0, a: 0 }; PROJECTION_TILE_SIZE * PROJECTION_TILE_SIZE],
    }
}

fn difference(eight: &mut Document, sixteen: &mut Document) -> (u32, f64) {
    let tiles = (SIZE as usize).div_ceil(PROJECTION_TILE_SIZE) as i32;
    let (mut worst, mut total, mut count) = (0u32, 0u64, 0u64);
    for y in 0..tiles {
        for x in 0..tiles {
            let point = ProjectionTilePoint::new(x, y);
            for (a, b) in narrowed(eight, point).iter().zip(narrowed(sixteen, point)) {
                for (a, b) in [(a.b, b.b), (a.g, b.g), (a.r, b.r), (a.a, b.a)] {
                    let diff = a.abs_diff(b) as u32;
                    worst = worst.max(diff);
                    total += diff as u64;
                    count += 1;
                }
            }
        }
    }
    (worst, total as f64 / count as f64)
}

fn simple(depth: Depth) -> (Document, Vec<LayerId>) {
    let mut builder = Document::builder("simple".into(), DocumentSize::new(SIZE, SIZE));
    builder.set_depth(depth);
    let modes = [
        BlendMode::Normal,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::Normal,
        BlendMode::SoftLight,
        BlendMode::ColorDodge,
        BlendMode::Normal,
    ];
    let mut ids = Vec::new();
    for (index, mode) in modes.iter().enumerate() {
        let opacity = if index == 0 { 255 } else { 110 };
        let kind = LayerKind::Raster(raster(index as u32 * 17 + 3, depth));
        ids.push(builder.add_layer(layer("layer", kind, *mode, opacity), None, ids.len()).unwrap());
    }
    (builder.build(), ids)
}

#[test]
fn sixteen_bit_documents_follow_eight_bit() {
    let mut visible = 0f64;
    for build in [build, simple] {
        let (mut eight, ids) = build(Depth::Eight);
        let (mut sixteen, wide_ids) = build(Depth::Sixteen);
        let (mut untouched, _) = build(Depth::Sixteen);
        assert_eq!(ids, wide_ids);
        settle(&mut eight);
        settle(&mut sixteen);
        settle(&mut untouched);
        let before = difference(&mut eight, &mut sixteen);
        edit(&mut eight, &ids);
        edit(&mut sixteen, &ids);
        settle(&mut eight);
        settle(&mut sixteen);
        let after = difference(&mut eight, &mut sixteen);
        let changed = difference(&mut untouched, &mut sixteen);
        visible = visible.max(changed.1);
        assert!(before.0 <= 8 && after.0 <= 8 && before.1 < 0.5 && after.1 < 0.5);
    }
    assert!(visible > 1.0);
}

#[test]
fn sixteen_bit_revisions_round_trip_and_stop_old_apps() {
    let (mut document, ids) = build(Depth::Sixteen);
    edit(&mut document, &ids);
    settle(&mut document);
    let (revision, tiles) = document.revision();
    let json = serde_json::to_value(&revision).unwrap();
    assert_eq!(json["depth"], "sixteen");
    assert!(json["layers"].as_array().unwrap().iter().any(|layer| layer["kind"].get("raster16").is_some()));
    assert!(tiles.iter().all(|(_, pixels)| pixels.depth() == Depth::Sixteen || pixels.bytes().len() == RASTER_TILE_PIXEL_COUNT * 4));
    let map = tiles.iter().cloned().collect();
    let mut loaded = Document::from_revision(&revision, &map, Participant(1)).unwrap();
    assert_eq!(loaded.depth(), Depth::Sixteen);
    settle(&mut loaded);
    let tile_count = (SIZE as usize).div_ceil(PROJECTION_TILE_SIZE) as i32;
    for y in 0..tile_count {
        for x in 0..tile_count {
            let point = ProjectionTilePoint::new(x, y);
            let a = document.reduced_tile(0, point).map(|pixels| pixels.bytes().to_vec());
            let b = loaded.reduced_tile(0, point).map(|pixels| pixels.bytes().to_vec());
            assert!(a == b);
        }
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "lowercase")]
    #[allow(dead_code)]
    enum OldKind {
        Raster { spans: serde_json::Value },
        Group { pass_through: bool, children: Vec<u64> },
        Solid { color: [u8; 4] },
        Adjustment { adjustment: serde_json::Value },
    }
    let rejected = json["layers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|layer| serde_json::from_value::<OldKind>(layer["kind"].clone()).is_err());
    assert!(rejected);
    let (eight, _) = build(Depth::Eight);
    let json = serde_json::to_value(&eight.revision().0).unwrap();
    assert!(json.get("depth").is_none());
}

#[test]
fn sixteen_bit_adjustments_follow_eight_bit() {
    use studio_core::layer::adjustment::{
        AdjustmentTable, BlackAndWhite, ChannelMixer, Curves, CurvePoint, Exposure, GradientMap, GradientStop, HueSaturation,
        HueShift, Levels, LevelsChannel, PhotoFilter, Vibrance,
    };
    let mut adjustments = Adjustment::defaults().to_vec();
    adjustments.extend([
        Adjustment::Invert,
        Adjustment::Posterize(Posterize { levels: 5, ..Posterize::default() }),
        Adjustment::Posterize(Posterize { levels: 7, sixteen_bit: true }),
        Adjustment::Threshold(Threshold { level: 140, ..Threshold::default() }),
        Adjustment::BrightnessContrast(BrightnessContrast { brightness: 30, contrast: 40, legacy: false }),
        Adjustment::BrightnessContrast(BrightnessContrast { brightness: -20, contrast: 60, legacy: true }),
        Adjustment::Levels(Levels {
            master: LevelsChannel { input_black: 20, input_white: 230, output_black: 10, output_white: 240, gamma: 140 },
            ..Levels::default()
        }),
        Adjustment::Curves(Curves {
            master: vec![CurvePoint { input: 0, output: 0 }, CurvePoint { input: 90, output: 140 }, CurvePoint { input: 255, output: 255 }],
            ..Curves::default()
        }),
        Adjustment::Exposure(Exposure { exposure: 0.7, offset: 0.02, gamma: 1.2 }),
        Adjustment::HueSaturation(HueSaturation {
            master: HueShift { hue: 40, saturation: 30, lightness: -20 },
            ..HueSaturation::default()
        }),
        Adjustment::BlackAndWhite(BlackAndWhite { tint: Some([200, 150, 90]), ..BlackAndWhite::default() }),
        Adjustment::ChannelMixer(ChannelMixer { red: [80, 30, 10, 5], ..ChannelMixer::default() }),
        Adjustment::GradientMap(GradientMap {
            stops: vec![
                GradientStop { location: 0, midpoint: 50, color: [20, 0, 80] },
                GradientStop { location: 4096, midpoint: 40, color: [255, 220, 90] },
            ],
            reversed: false,
        }),
        Adjustment::PhotoFilter(PhotoFilter { density: 60, preserve_luminosity: true, ..PhotoFilter::default() }),
        Adjustment::Vibrance(Vibrance { vibrance: 50, saturation: -20 }),
    ]);
    for adjustment in &adjustments {
        let table = AdjustmentTable::new(adjustment);
        let (mut total, mut far, mut count) = (0u64, 0u64, 0u64);
        for index in 0..20000u32 {
            let value = noise(7, index);
            let pixel = Bgra8 { b: value as u8, g: (value >> 8) as u8, r: (value >> 16) as u8, a: 255 };
            let eight = table.apply(pixel);
            let sixteen = table.apply16(Bgra16::from_bgra8(pixel)).to_bgra8();
            for (a, b) in [(eight.b, sixteen.b), (eight.g, sixteen.g), (eight.r, sixteen.r)] {
                let diff = a.abs_diff(b) as u64;
                total += diff;
                far += (diff > 2) as u64;
                count += 1;
            }
        }
        let mean = total as f64 / count as f64;
        let far = far as f64 / count as f64;
        assert!(mean < 0.6 && far < 0.01, "{} mean {mean} far {far}", adjustment.name());
    }
}

#[test]
fn sixteen_bit_history_replays_at_sixteen_bits() {
    let (mut document, ids) = simple(Depth::Sixteen);
    settle(&mut document);
    edit(&mut document, &ids);
    settle(&mut document);
    let edited = digest(&mut document);
    let (mut replay, mut timelapse) = document.timelapse().unwrap();
    assert_eq!(replay.depth(), Depth::Sixteen);
    while !timelapse.is_finished() {
        timelapse.advance(&mut replay, 1000);
    }
    settle(&mut replay);
    let (most, _) = difference(&mut document, &mut replay);
    assert_eq!(most, 0);
    for _ in 0..3 {
        document.submit(OperationKind::Undo);
    }
    settle(&mut document);
    assert_ne!(digest(&mut document), edited);
    for _ in 0..3 {
        document.submit(OperationKind::Redo);
    }
    settle(&mut document);
    assert_eq!(digest(&mut document), edited);
}
