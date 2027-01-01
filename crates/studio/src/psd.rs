mod adjustment;
mod effects;
mod paint;
mod pixels;
mod vector;

use std::{collections::HashMap, num::NonZeroU32, path::Path};

use anyhow::{Context as _, Result, bail};
use studio_core::{
    document::Document,
    layer::{
        Group, Layer, LayerKind, LayerMask,
        blend::BlendMode,
        mask::MaskBlock,
        raster::{AnyCel, AnyRaster, RASTER_TILE_PIXEL_COUNT, RASTER_TILE_SIZE, Raster, RasterCel, RasterSpan},
    },
    pixel::{Bgra8, Bgra16, Color, Depth},
    space::{DocumentSize, DocumentVector, TileGridPoint},
};
use studio_psd::{
    Psd,
    constants::{self as psd, ChannelId, ColorMode, SectionDivider, tag},
    descriptor::{Value, descriptor_block},
    layer_and_mask::{ChannelData, LayerRecord, MaskRect},
    tagged_blocks::SectionDividerSetting,
    vector::VectorMaskSetting,
};

use pixels::{Channel, Mode, Pixels, Plan, SparseMask};
use vector::{Bounds, Coverage};

pub const EXTENSIONS: [&str; 2] = ["psd", "psb"];

pub fn is_psd(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

#[derive(Default)]
pub struct Notes {
    order: Vec<&'static str>,
    names: HashMap<&'static str, Vec<String>>,
}

impl Notes {
    fn add(&mut self, kind: &'static str, name: impl Into<String>) {
        if !self.names.contains_key(kind) {
            self.order.push(kind);
        }
        let names = self.names.entry(kind).or_default();
        let name = name.into();
        if !names.contains(&name) {
            names.push(name);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub fn message(&self, title: &str) -> String {
        let mut lines = vec![format!("{title}: PSD에서 옮기지 못한 것이 있어요.")];
        for kind in &self.order {
            let names = &self.names[kind];
            let shown: Vec<&str> = names.iter().take(5).map(String::as_str).collect();
            let more = names.len().saturating_sub(shown.len());
            let mut line = format!("· {kind}");
            if !shown.is_empty() && !shown.iter().all(|name| name.is_empty()) {
                line.push_str(&format!(": {}", shown.join(", ")));
                if more > 0 {
                    line.push_str(&format!(" 외 {more}개"));
                }
            }
            lines.push(line);
        }
        lines.join("\n")
    }
}

const ADJUSTMENT: &str = "조정 레이어는 빠짐";
const ADJUSTMENT_COLOR: &str = "RGB가 아닌 문서의 조정 레이어는 RGB로 바꾼 색에 적용해서 결과가 다를 수 있음";
const EFFECTS: &str = "레이어 효과는 빠짐";
const GLOBAL_ANGLE: u16 = 1037;

fn kind_note(kind: &'static str) -> &'static str {
    match kind {
        "경사와 엠보스" => "경사와 엠보스 효과는 빠짐",
        "새틴" => "새틴 효과는 빠짐",
        "패턴 오버레이" => "패턴 오버레이 효과는 빠짐",
        "그라디언트 내부 광선" => "그라디언트로 칠한 내부 광선은 빠짐",
        "그라디언트 외부 광선" => "그라디언트로 칠한 외부 광선은 빠짐",
        "그라디언트, 패턴 테두리" => "그라디언트, 패턴으로 칠한 테두리 효과는 빠짐",
        "읽지 못한 효과 블렌드 모드" => "블렌드 모드를 읽지 못한 효과는 빠짐",
        "정밀 광선" => "'정밀' 기법 광선은 '부드럽게'로 그림",
        _ => "읽지 못한 레이어 효과는 빠짐",
    }
}
const VECTOR_MASK: &str = "읽지 못한 벡터 마스크는 빠짐";
const STROKE: &str = "도형 테두리는 빠짐";
const FEATHER: &str = "마스크 페더를 정확히 옮기지 못함";
const MAX_FEATHER: f64 = 1000.;
const MAX_FEATHER_PIXELS: usize = 1 << 26;
const TEXT: &str = "텍스트는 픽셀로 바뀜";
const SMART_OBJECT: &str = "스마트 오브젝트는 픽셀로 바뀜";
const FILL: &str = "그라디언트, 패턴 채우기는 픽셀로 바뀜";
const FILL_MISSING: &str = "픽셀이 저장되지 않은 그라디언트, 패턴 채우기는 빠짐";
const SHAPE: &str = "테두리가 있는 도형은 픽셀로 바뀜";
const BLENDING_OPTIONS: &str = "고급 혼합 옵션(혼합 조건, 클리핑 혼합, 녹아웃)은 빠짐";
const ARTBOARD: &str = "아트보드는 그룹으로 바뀜 (배경색 빠짐)";
const FILL_OPACITY: &str = "채우기 불투명도를 불투명도에 합침 (특수 블렌드라 결과가 다를 수 있음)";
const BROKEN_CHANNEL: &str = "픽셀을 읽지 못한 채널이 있음";
const DUOTONE: &str = "듀오톤은 회색으로 읽음";
const COLOR_PROFILE: &str = "읽지 못한 색 프로파일은 무시함";
const COMPOSITE_LAYER: &str = "PSD 합성 (비교용)";

pub fn open(path: &Path) -> Result<(Document, Notes)> {
    let file =
        std::fs::File::open(path).with_context(|| format!("{} 열기 실패", path.display()))?;
    let data = unsafe { memmap2::Mmap::map(&file) }
        .with_context(|| format!("{} 읽기 실패", path.display()))?;
    let title = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".into());
    let psd = Psd::read(&data).with_context(|| format!("{} 읽기 실패", path.display()))?;
    let mut notes = Notes::default();
    let document = build(&psd, title, &mut notes)?;
    Ok((document, notes))
}

struct Source<'p, 'a> {
    psd: &'p Psd<'a>,
    plan: Plan,
}

enum Node {
    Layer(usize),
    Group(usize, Vec<Node>),
}

fn build(psd: &Psd, title: String, notes: &mut Notes) -> Result<Document> {
    let header = &psd.header;
    let mode = match header.color_mode {
        ColorMode::Rgb => Mode::Rgb,
        ColorMode::Grayscale => Mode::Gray,
        ColorMode::Cmyk => Mode::Cmyk,
        ColorMode::Lab => Mode::Lab,
        ColorMode::Indexed => Mode::Indexed,
        ColorMode::Bitmap => Mode::Bitmap,
        ColorMode::Duotone => {
            notes.add(DUOTONE, "");
            Mode::Gray
        }
        mode => bail!("{mode:?} 색상 모드는 아직 열 수 없어요"),
    };
    let depth_ok = match mode {
        Mode::Bitmap => header.depth == 1,
        _ => matches!(header.depth, 8 | 16 | 32),
    };
    if !depth_ok {
        bail!("{}비트 PSD는 아직 열 수 없어요", header.depth);
    }
    let plan = match Plan::new(mode, header.depth, psd.icc_profile()) {
        Ok((plan, fallback)) => {
            if let Some(fallback) = fallback {
                notes.add(fallback, "");
            }
            plan
        }
        Err(error) => {
            eprintln!("PSD 색 변환 준비 실패: {error}");
            notes.add(COLOR_PROFILE, "");
            Plan::new(mode, header.depth, None)?.0
        }
    };
    let mut plan = plan;
    if mode == Mode::Indexed {
        let data = psd.color_mode_data;
        plan.palette = (0..256)
            .map(|index| {
                let at = |channel: usize| data.get(channel * 256 + index).copied().unwrap_or(0);
                [at(0), at(1), at(2)]
            })
            .collect();
        plan.transparent = psd.transparency_color_index();
    }
    let source = Source { psd, plan };
    let mut builder = Document::builder(title, DocumentSize::new(header.width, header.height));
    builder.set_color_space(source.plan.color_space);
    if source.plan.wide {
        builder.set_depth(Depth::Sixteen);
    }
    if let Some(ppi) = psd.resolution() {
        builder.set_ppi(ppi);
    }
    let mut root = Vec::new();
    let mut active = None;
    if let Some(info) = psd.layer_info() {
        let tree = tree(&info.records);
        for node in &tree {
            if let Some(id) = add(&source, node, None, &mut builder, &mut root, notes) {
                active = Some(id);
            }
        }
    }
    let show_composite = !notes.is_empty() || root.is_empty();
    if show_composite && let Some(mut layer) = composite(&source) {
        let is_reference = !root.is_empty();
        if is_reference {
            layer.set_visible(false);
            layer.set_locked(true);
        }
        let index = root.len();
        if let Some(id) = builder.add_layer(layer, None, index) {
            root.push(id);
            if !is_reference {
                active = Some(id);
            }
        }
    }
    let mut document = builder.build();
    if let Some(id) = active {
        document.set_active_layer(id);
    }
    Ok(document)
}

fn divider(record: &LayerRecord) -> Option<SectionDividerSetting> {
    let data = record
        .tagged_blocks
        .get(&tag::SECTION_DIVIDER_SETTING)
        .or_else(|| {
            record
                .tagged_blocks
                .get(&tag::NESTED_SECTION_DIVIDER_SETTING)
        })?;
    SectionDividerSetting::parse(data).ok()
}

fn tree(records: &[LayerRecord]) -> Vec<Node> {
    let mut stack: Vec<Vec<Node>> = vec![Vec::new()];
    for (index, record) in records.iter().enumerate() {
        match divider(record).map(|setting| setting.kind) {
            Some(SectionDivider::BoundingSectionDivider) => stack.push(Vec::new()),
            Some(SectionDivider::OpenFolder | SectionDivider::ClosedFolder) => {
                let children = if stack.len() > 1 {
                    stack.pop().unwrap()
                } else {
                    Vec::new()
                };
                stack.last_mut().unwrap().push(Node::Group(index, children));
            }
            _ => stack.last_mut().unwrap().push(Node::Layer(index)),
        }
    }
    while stack.len() > 1 {
        let children = stack.pop().unwrap();
        stack.last_mut().unwrap().extend(children);
    }
    stack.pop().unwrap()
}

fn add(
    source: &Source,
    node: &Node,
    parent: Option<studio_core::layer::LayerId>,
    builder: &mut studio_core::document::DocumentBuilder,
    siblings: &mut Vec<studio_core::layer::LayerId>,
    notes: &mut Notes,
) -> Option<studio_core::layer::LayerId> {
    let info = source.psd.layer_info()?;
    let index = match node {
        Node::Layer(index) | Node::Group(index, _) => *index,
    };
    let record = &info.records[index];
    let channels = &info.channel_image_data[index];
    let layer = match node {
        Node::Group(..) => Some(group_layer(source, record, channels, notes)),
        Node::Layer(_) => layer(source, record, channels, notes),
    }?;
    let id = builder.add_layer(layer, parent, siblings.len())?;
    siblings.push(id);
    let mut last = Some(id);
    if let Node::Group(_, children) = node {
        let mut inner = Vec::new();
        for child in children {
            if let Some(child) = add(source, child, Some(id), builder, &mut inner, notes) {
                last = Some(child);
            }
        }
    }
    last
}

fn blend_mode(mode: Option<psd::BlendMode>) -> BlendMode {
    match mode {
        None | Some(psd::BlendMode::PassThrough | psd::BlendMode::Normal) => BlendMode::Normal,
        Some(psd::BlendMode::Dissolve) => BlendMode::Dissolve,
        Some(psd::BlendMode::Darken) => BlendMode::Darken,
        Some(psd::BlendMode::Multiply) => BlendMode::Multiply,
        Some(psd::BlendMode::ColorBurn) => BlendMode::ColorBurn,
        Some(psd::BlendMode::LinearBurn) => BlendMode::LinearBurn,
        Some(psd::BlendMode::DarkerColor) => BlendMode::DarkerColor,
        Some(psd::BlendMode::Lighten) => BlendMode::Lighten,
        Some(psd::BlendMode::Screen) => BlendMode::Screen,
        Some(psd::BlendMode::ColorDodge) => BlendMode::ColorDodge,
        Some(psd::BlendMode::LinearDodge) => BlendMode::LinearDodge,
        Some(psd::BlendMode::LighterColor) => BlendMode::LighterColor,
        Some(psd::BlendMode::Overlay) => BlendMode::Overlay,
        Some(psd::BlendMode::SoftLight) => BlendMode::SoftLight,
        Some(psd::BlendMode::HardLight) => BlendMode::HardLight,
        Some(psd::BlendMode::VividLight) => BlendMode::VividLight,
        Some(psd::BlendMode::LinearLight) => BlendMode::LinearLight,
        Some(psd::BlendMode::PinLight) => BlendMode::PinLight,
        Some(psd::BlendMode::HardMix) => BlendMode::HardMix,
        Some(psd::BlendMode::Difference) => BlendMode::Difference,
        Some(psd::BlendMode::Exclusion) => BlendMode::Exclusion,
        Some(psd::BlendMode::Subtract) => BlendMode::Subtract,
        Some(psd::BlendMode::Divide) => BlendMode::Divide,
        Some(psd::BlendMode::Hue) => BlendMode::Hue,
        Some(psd::BlendMode::Saturation) => BlendMode::Saturation,
        Some(psd::BlendMode::Color) => BlendMode::Color,
        Some(psd::BlendMode::Luminosity) => BlendMode::Luminosity,
    }
}

fn is_special_fill_mode(mode: Option<psd::BlendMode>) -> bool {
    matches!(
        mode,
        Some(
            psd::BlendMode::ColorBurn
                | psd::BlendMode::LinearBurn
                | psd::BlendMode::ColorDodge
                | psd::BlendMode::LinearDodge
                | psd::BlendMode::VividLight
                | psd::BlendMode::LinearLight
                | psd::BlendMode::HardMix
                | psd::BlendMode::Difference
        )
    )
}

fn has_any(record: &LayerRecord, keys: &[tag::Tag]) -> bool {
    keys.iter().any(|key| record.tagged_blocks.contains(key))
}

fn apply_common(
    source: &Source,
    record: &LayerRecord,
    channels: &[ChannelData],
    mut layer: Layer,
    mode: PathMode,
    notes: &mut Notes,
) -> Layer {
    let fill = record
        .tagged_blocks
        .get(&tag::BLEND_FILL_OPACITY)
        .and_then(studio_psd::tagged_blocks::fill_opacity)
        .unwrap_or(255);
    let bounds = (record.width() > 0 && record.height() > 0).then(|| {
        [
            record.left,
            record.top,
            record.left + record.width() as i32,
            record.top + record.height() as i32,
        ]
    });
    let global_angle = source
        .psd
        .image_resources
        .get(GLOBAL_ANGLE)
        .and_then(|data| Some(i32::from_be_bytes(data.get(..4)?.try_into().ok()?) as f64))
        .unwrap_or(120.);
    let converted = record
        .tagged_blocks
        .get(&tag::OBJECT_BASED_EFFECTS_LAYER_INFO)
        .or_else(|| record.tagged_blocks.get(&tag::OBJECT_BASED_EFFECTS_LAYER_INFO_V1))
        .or_else(|| record.tagged_blocks.get(&tag::OBJECT_BASED_EFFECTS_LAYER_INFO_V0))
        .and_then(|data| effects::convert(data, global_angle, fill, bounds));
    let styled = converted
        .as_ref()
        .is_some_and(|converted| !converted.effects.effects.is_empty());
    if fill < 255 && is_special_fill_mode(record.blend_mode) && !styled {
        notes.add(FILL_OPACITY, record.name.clone());
    }
    if styled {
        layer.set_opacity(record.opacity);
    } else {
        layer.set_opacity(((record.opacity as u32 * fill as u32 + 127) / 255) as u8);
    }
    match &converted {
        Some(converted) => {
            for kind in &converted.missing {
                notes.add(kind_note(kind), record.name.clone());
            }
            if styled {
                layer.set_effects(converted.effects.clone());
            }
        }
        None if has_any(
            record,
            &[
                tag::OBJECT_BASED_EFFECTS_LAYER_INFO,
                tag::OBJECT_BASED_EFFECTS_LAYER_INFO_V0,
                tag::OBJECT_BASED_EFFECTS_LAYER_INFO_V1,
                tag::EFFECTS_LAYER,
            ],
        ) =>
        {
            notes.add(EFFECTS, record.name.clone());
        }
        None => {}
    }
    layer.set_visible(record.flags.visible);
    layer.set_clipped(record.clipping);
    let locked = record
        .tagged_blocks
        .get(&tag::PROTECTED_SETTING)
        .and_then(|data| Some(u32::from_be_bytes(data.get(..4)?.try_into().ok()?)))
        .is_some_and(|flags| flags & 0x8000_0002 != 0);
    layer.set_locked(locked);
    if has_blending_options(record) {
        notes.add(BLENDING_OPTIONS, record.name.clone());
    }
    match mask(source, record, channels, mode, notes) {
        Some(mask) => layer.with_mask(mask),
        None => layer,
    }
}

fn has_blending_options(record: &LayerRecord) -> bool {
    let flag = |key: &tag::Tag, default: u8| {
        record
            .tagged_blocks
            .get(key)
            .and_then(|data| data.first().copied())
            .is_some_and(|value| value != default)
    };
    let ranges = record
        .blending_ranges
        .chunks_exact(4)
        .any(|range| range != [0, 0, 255, 255]);
    ranges
        || flag(&tag::BLEND_CLIPPING_ELEMENTS, 1)
        || flag(&tag::BLEND_INTERIOR_ELEMENTS, 0)
        || flag(&tag::KNOCKOUT_SETTING, 0)
        || flag(&tag::TRANSPARENCY_SHAPES_LAYER, 1)
}

fn group_layer(
    source: &Source,
    record: &LayerRecord,
    channels: &[ChannelData],
    notes: &mut Notes,
) -> Layer {
    let setting = divider(record);
    let mode = setting
        .and_then(|setting| setting.blend_mode)
        .or(record.blend_mode);
    if has_any(
        record,
        &[
            tag::ARTBOARD_DATA1,
            tag::ARTBOARD_DATA2,
            tag::ARTBOARD_DATA3,
        ],
    ) {
        notes.add(ARTBOARD, record.name.clone());
    }
    let mut group = Group::new();
    group.set_pass_through(mode == Some(psd::BlendMode::PassThrough));
    let mut layer = Layer::new(record.name.clone(), LayerKind::Group(group));
    layer.set_blend_mode(blend_mode(mode));
    apply_common(source, record, channels, layer, PathMode::Pixels, notes)
}

fn layer(
    source: &Source,
    record: &LayerRecord,
    channels: &[ChannelData],
    notes: &mut Notes,
) -> Option<Layer> {
    let name = record.name.clone();
    if has_any(record, &tag::ADJUSTMENTS) {
        let converted = studio_psd::adjustments::adjustment(&record.tagged_blocks)
            .and_then(Result::ok)
            .and_then(|data| adjustment::convert(&data, source.psd.header.depth));
        let Some(converted) = converted else {
            notes.add(ADJUSTMENT, name);
            return None;
        };
        if source.psd.header.color_mode != ColorMode::Rgb {
            notes.add(ADJUSTMENT_COLOR, name.clone());
        }
        let mut layer = Layer::new(
            name,
            LayerKind::Adjustment(studio_core::layer::adjustment::AdjustmentLayer::new(converted)),
        );
        layer.set_blend_mode(blend_mode(record.blend_mode));
        return Some(apply_common(source, record, channels, layer, PathMode::Pixels, notes));
    }
    let has_path = has_path(record);
    let (stroke_enabled, fill_enabled) = stroke(record);
    let mut cel = raster(source, record, channels, notes);
    let mut painted = false;
    if cel.is_none()
        && fill_enabled
        && let Some(descriptor) = record
            .tagged_blocks
            .get(&tag::GRADIENT_FILL_SETTING)
            .and_then(|data| descriptor_block(data).ok())
    {
        let header = &source.psd.header;
        let document = Bounds {
            left: 0,
            top: 0,
            right: header.width as i32,
            bottom: header.height as i32,
        };
        let anchor = gradient_anchor(source, record).unwrap_or(document);
        let area = if has_path {
            anchor.intersect(document)
        } else {
            document
        };
        match paint::Gradient::new(&descriptor, anchor) {
            Some(gradient) => {
                cel = gradient.render(area).map(|cel| widen(cel, source.plan.wide));
                painted = true;
            }
            None => notes.add(FILL_MISSING, name.clone()),
        }
    }
    let solid = record
        .tagged_blocks
        .get(&tag::SOLID_COLOR_SHEET_SETTING)
        .and_then(solid_color)
        .filter(|_| !has_path || (fill_enabled && (!stroke_enabled || cel.is_none())));
    let mut mode = PathMode::Pixels;
    let kind = match solid {
        Some(color) => {
            if has_path && stroke_enabled {
                notes.add(STROKE, name.clone());
            }
            mode = PathMode::Solid;
            LayerKind::Solid(color)
        }
        None => {
            if has_any(
                record,
                &[tag::TYPE_TOOL_OBJECT_SETTING, tag::TYPE_TOOL_INFO],
            ) {
                notes.add(TEXT, name.clone());
            } else if has_any(
                record,
                &[
                    tag::SMART_OBJECT_LAYER_DATA1,
                    tag::SMART_OBJECT_LAYER_DATA2,
                    tag::PLACED_LAYER1,
                    tag::PLACED_LAYER2,
                ],
            ) {
                notes.add(SMART_OBJECT, name.clone());
            } else if has_any(
                record,
                &[tag::GRADIENT_FILL_SETTING, tag::PATTERN_FILL_SETTING],
            ) {
                if painted {
                    mode = PathMode::Solid;
                } else if cel.is_some() {
                    notes.add(FILL, name.clone());
                } else if !has_any(record, &[tag::GRADIENT_FILL_SETTING]) {
                    notes.add(FILL_MISSING, name.clone());
                }
            } else if has_path && stroke_enabled {
                notes.add(SHAPE, name.clone());
                mode = PathMode::Skip;
            }
            LayerKind::Raster(single_raster(cel, source.plan.wide))
        }
    };
    let mut layer = Layer::new(name, kind);
    layer.set_blend_mode(blend_mode(record.blend_mode));
    Some(apply_common(source, record, channels, layer, mode, notes))
}

fn gradient_anchor(source: &Source, record: &LayerRecord) -> Option<Bounds> {
    let header = &source.psd.header;
    if let Some(path) = record
        .tagged_blocks
        .get(&tag::VECTOR_MASK_SETTING1)
        .or_else(|| record.tagged_blocks.get(&tag::VECTOR_MASK_SETTING2))
        .and_then(|data| VectorMaskSetting::read(data).ok())
        .filter(|path| !path.is_disabled())
        && let Some(extent) = Coverage::new(&path.path, header.width, header.height).extent()
    {
        return Some(extent);
    }
    if let Some(data) = &record.mask_data
        && !data.user.flags.mask_disabled
        && data.user.background_color == 0
        && data.user.width() > 0
        && data.user.height() > 0
    {
        return Some(Bounds {
            left: data.user.left,
            top: data.user.top,
            right: data.user.left + data.user.width() as i32,
            bottom: data.user.top + data.user.height() as i32,
        });
    }
    (record.width() > 0 && record.height() > 0).then(|| Bounds {
        left: record.left,
        top: record.top,
        right: record.right,
        bottom: record.bottom,
    })
}

fn stroke(record: &LayerRecord) -> (bool, bool) {
    let Some(descriptor) = record
        .tagged_blocks
        .get(&tag::VECTOR_STROKE_DATA)
        .and_then(|data| descriptor_block(data).ok())
    else {
        return (false, true);
    };
    let flag = |key: &[u8], default: bool| match descriptor.get(key) {
        Some(Value::Boolean(value)) => *value,
        _ => default,
    };
    (flag(b"strokeEnabled", false), flag(b"fillEnabled", true))
}

fn solid_color(data: &[u8]) -> Option<Bgra8> {
    let descriptor = descriptor_block(data).ok()?;
    let Value::Descriptor(color) = descriptor.get(b"Clr ")? else {
        return None;
    };
    let component = |keys: &[&[u8]]| -> Option<f64> {
        keys.iter().find_map(|key| match color.get(key)? {
            Value::Double(value) => Some(*value),
            Value::UnitFloat { value, .. } => Some(*value),
            _ => None,
        })
    };
    let byte = |value: f64| value.round().clamp(0., 255.) as u8;
    match color.class_id.as_slice() {
        b"RGBC" => {
            let (r, g, b) = match (
                component(&[b"Rd  "]),
                component(&[b"Grn "]),
                component(&[b"Bl  "]),
            ) {
                (Some(r), Some(g), Some(b)) => (r, g, b),
                _ => (
                    component(&[b"redFloat"])? * 255.,
                    component(&[b"greenFloat"])? * 255.,
                    component(&[b"blueFloat"])? * 255.,
                ),
            };
            Some(Bgra8 {
                b: byte(b),
                g: byte(g),
                r: byte(r),
                a: 255,
            })
        }
        b"Grsc" => {
            let value = byte(255. - component(&[b"Gry "])? * 2.55);
            Some(Bgra8 {
                b: value,
                g: value,
                r: value,
                a: 255,
            })
        }
        _ => None,
    }
}

fn rows<'a>(
    source: &Source,
    record: &LayerRecord,
    channels: &[ChannelData<'a>],
    id: ChannelId,
    notes: &mut Notes,
) -> Option<studio_psd::compression::Rows<'a>> {
    let position = record.channel_info.iter().position(|info| info.id == id)?;
    let data = channels.get(position)?;
    let (width, height) = record.channel_size(id);
    if width == 0 || height == 0 || data.is_empty() {
        return None;
    }
    let header = &source.psd.header;
    match data.rows(width, height, header.depth, header.version) {
        Ok(rows) => Some(rows),
        Err(error) => {
            eprintln!("PSD 채널 읽기 실패 ({}, {id:?}): {error}", record.name);
            notes.add(BROKEN_CHANNEL, record.name.clone());
            None
        }
    }
}

fn raster(
    source: &Source,
    record: &LayerRecord,
    channels: &[ChannelData],
    notes: &mut Notes,
) -> Option<AnyCel> {
    let (width, height) = (record.width(), record.height());
    if width == 0 || height == 0 {
        return None;
    }
    let color: Vec<Channel> = (0..source.plan.mode.channels() as u16)
        .map(|index| {
            Channel::new(rows(
                source,
                record,
                channels,
                ChannelId::Color(index),
                notes,
            ))
        })
        .collect();
    let alpha = Channel::new(rows(
        source,
        record,
        channels,
        ChannelId::TransparencyMask,
        notes,
    ));
    if !alpha.is_present() && color.iter().all(|channel| !channel.is_present()) {
        return None;
    }
    let mut pixels = Pixels {
        plan: &source.plan,
        width,
        height,
        color,
        alpha,
        unmatte: false,
    };
    let cel = pixels.decode(DocumentVector::new(record.left, record.top));
    if pixels.failed() {
        notes.add(BROKEN_CHANNEL, record.name.clone());
    }
    cel
}

struct StoredMask {
    bounds: Bounds,
    outside: u8,
    values: Option<SparseMask>,
}

impl StoredMask {
    fn sample(&self, x: i32, y: i32) -> u8 {
        let bounds = self.bounds;
        match &self.values {
            Some(values)
                if x >= bounds.left && x < bounds.right && y >= bounds.top && y < bounds.bottom =>
            {
                values
                    .get((x - bounds.left) as usize, (y - bounds.top) as usize)
                    .unwrap_or(self.outside)
            }
            _ => self.outside,
        }
    }
}

fn with_density(value: u8, density: Option<u8>) -> u8 {
    match density {
        Some(density) => 255 - ((255 - value as u32) * density as u32 / 255) as u8,
        None => value,
    }
}

fn vector_mask(record: &LayerRecord, notes: &mut Notes) -> Option<VectorMaskSetting> {
    let data = record
        .tagged_blocks
        .get(&tag::VECTOR_MASK_SETTING1)
        .or_else(|| record.tagged_blocks.get(&tag::VECTOR_MASK_SETTING2))?;
    match VectorMaskSetting::read(data) {
        Ok(setting) => Some(setting),
        Err(_) => {
            notes.add(VECTOR_MASK, record.name.clone());
            None
        }
    }
}

fn mask(
    source: &Source,
    record: &LayerRecord,
    channels: &[ChannelData],
    mode: PathMode,
    notes: &mut Notes,
) -> Option<LayerMask> {
    let data = record.mask_data.as_ref();
    let parameters = data.and_then(|data| data.parameters);
    let feather = |value: Option<f64>| {
        value
            .filter(|value| value.is_finite() && *value > 0.)
            .map_or(0., |value| value.min(MAX_FEATHER))
    };
    let user_feather = feather(parameters.and_then(|parameters| parameters.user_mask_feather));
    let vector_feather = feather(parameters.and_then(|parameters| parameters.vector_mask_feather));
    let name = record.name.as_str();
    let user_density = parameters.and_then(|parameters| parameters.user_mask_density);
    let vector_density = parameters.and_then(|parameters| parameters.vector_mask_density);
    let has_channel = |id: ChannelId| record.channel_info.iter().any(|info| info.id == id);
    let real = data
        .and_then(|data| data.real)
        .filter(|_| has_channel(ChannelId::RealUserLayerMask));
    let user = data.filter(|_| has_channel(ChannelId::UserLayerMask) || real.is_none());
    let path = (mode != PathMode::Skip)
        .then(|| vector_mask(record, notes))
        .flatten();
    let stored = |rect: MaskRect, id: ChannelId, density: Option<u8>, notes: &mut Notes| {
        let (mut left, mut top) = (rect.left, rect.top);
        if rect.flags.pos_relative_to_layer {
            left += record.left;
            top += record.top;
        }
        let outside = with_density(rect.background_color, density);
        let values = rows(source, record, channels, id, notes).map(|rows| {
            let mut channel = Channel::new(Some(rows));
            let mask = SparseMask::decode(
                &mut channel,
                rect.width(),
                rect.height(),
                source.psd.header.depth,
                outside,
                |value| with_density(value, density),
            );
            if channel.failed {
                notes.add(BROKEN_CHANNEL, record.name.clone());
            }
            mask
        });
        StoredMask {
            bounds: Bounds {
                left,
                top,
                right: left + rect.width() as i32,
                bottom: top + rect.height() as i32,
            },
            outside,
            values,
        }
    };
    let user_enabled = data.is_some_and(|data| !data.user.flags.mask_disabled);
    let from_render = data.is_some_and(|data| data.user.flags.user_mask_from_render);
    let user = user.map(|data| data.user);
    let path = path.filter(|path| !path.is_disabled() || (real.is_none() && user.is_none()));
    let Some(path) = path else {
        let (rect, id) = match real {
            Some(real) => (real, ChannelId::RealUserLayerMask),
            None => (user?, ChannelId::UserLayerMask),
        };
        let density = if from_render && has_path(record) {
            vector_density.or(user_density)
        } else {
            user_density.or(vector_density)
        };
        let mask = stored(rect, id, density, notes);
        let radius = if from_render && has_path(record) {
            vector_feather
        } else {
            user_feather
        };
        return Some(build_mask(&mask, None, user_enabled, radius, name, notes));
    };
    let base = match (mode, real, user) {
        (PathMode::Pixels, Some(real), _) => {
            let mask = stored(
                real,
                ChannelId::RealUserLayerMask,
                user_density.or(vector_density),
                notes,
            );
            return Some(build_mask(
                &mask,
                None,
                user_enabled,
                user_feather,
                name,
                notes,
            ));
        }
        (PathMode::Pixels, None, Some(rect)) if from_render => {
            let mask = stored(
                rect,
                ChannelId::UserLayerMask,
                vector_density.or(user_density),
                notes,
            );
            return Some(build_mask(
                &mask,
                None,
                user_enabled,
                vector_feather,
                name,
                notes,
            ));
        }
        (_, Some(real), _) if user_enabled => Some(stored(
            real,
            ChannelId::RealUserLayerMask,
            user_density,
            notes,
        )),
        (_, None, Some(rect)) if user_enabled && !from_render => {
            Some(stored(rect, ChannelId::UserLayerMask, user_density, notes))
        }
        _ => None,
    };
    let header = &source.psd.header;
    let vector = VectorMask {
        coverage: Coverage::new(&path.path, header.width, header.height),
        density: vector_density,
        limit: Bounds {
            left: 0,
            top: 0,
            right: header.width as i32,
            bottom: header.height as i32,
        }
        .union(Bounds {
            left: record.left,
            top: record.top,
            right: record.right,
            bottom: record.bottom,
        }),
    };
    let base = base.unwrap_or(StoredMask {
        bounds: Bounds {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        outside: 255,
        values: None,
    });
    let radius = if base.values.is_some() {
        if user_feather != vector_feather && user_feather > 0. && vector_feather > 0. {
            notes.add(FEATHER, record.name.clone());
        }
        user_feather.max(vector_feather)
    } else {
        vector_feather
    };
    Some(build_mask(
        &base,
        Some(&vector),
        !path.is_disabled(),
        radius,
        name,
        notes,
    ))
}

#[derive(Clone, Copy, PartialEq)]
enum PathMode {
    Skip,
    Pixels,
    Solid,
}

fn has_path(record: &LayerRecord) -> bool {
    has_any(
        record,
        &[tag::VECTOR_MASK_SETTING1, tag::VECTOR_MASK_SETTING2],
    )
}

struct VectorMask {
    coverage: Coverage,
    density: Option<u8>,
    limit: Bounds,
}

impl VectorMask {
    fn value(&self, coverage: f32) -> u8 {
        with_density((coverage * 255.).round() as u8, self.density)
    }
}

fn build_mask(
    user: &StoredMask,
    vector: Option<&VectorMask>,
    is_enabled: bool,
    feather: f64,
    name: &str,
    notes: &mut Notes,
) -> LayerMask {
    let user_bounds = if user.values.is_some() {
        user.bounds
    } else {
        Bounds {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        }
    };
    let (outside, bounds) = match vector {
        None => (user.outside, user_bounds),
        Some(vector) => {
            let vector_outside = vector.value(vector.coverage.outside());
            let outside = (user.outside as u32 * vector_outside as u32 / 255) as u8;
            let path = vector.coverage.bounds().intersect(vector.limit);
            let bounds = match (vector_outside, user.outside) {
                (0, 0) => path.intersect(user_bounds),
                (0, _) => path,
                (_, 0) => user_bounds,
                _ => path.union(user_bounds),
            };
            (outside, bounds)
        }
    };
    let size = RASTER_TILE_SIZE;
    let mut blocks = Vec::new();
    match vector {
        None => {
            if let Some(values) = &user.values {
                for ((tile_x, tile_y), block) in &values.blocks {
                    blocks.push((TileGridPoint::new(*tile_x, *tile_y), **block));
                }
            }
        }
        Some(vector) if !bounds.is_empty() => {
            let (width, height) = (bounds.width(), bounds.height());
            for tile_y in 0..height.div_ceil(size) {
                for tile_x in 0..width.div_ceil(size) {
                    let tile = Bounds {
                        left: bounds.left + (tile_x * size) as i32,
                        top: bounds.top + (tile_y * size) as i32,
                        right: (bounds.left + ((tile_x + 1) * size) as i32).min(bounds.right),
                        bottom: (bounds.top + ((tile_y + 1) * size) as i32).min(bounds.bottom),
                    };
                    let coverage = vector.coverage.band(tile);
                    let mut block: MaskBlock = [outside; RASTER_TILE_PIXEL_COUNT];
                    for y in 0..tile.height() {
                        for x in 0..tile.width() {
                            let value = user.sample(tile.left + x as i32, tile.top + y as i32);
                            let path = vector.value(coverage[y * tile.width() + x]);
                            block[y * size + x] = (value as u32 * path as u32 / 255) as u8;
                        }
                    }
                    if block.iter().any(|value| *value != outside) {
                        blocks.push((TileGridPoint::new(tile_x as i32, tile_y as i32), block));
                    }
                }
            }
        }
        Some(_) => {}
    }
    let (bounds, blocks) = if feather > 0. && !blocks.is_empty() {
        match blur(bounds, blocks, outside, feather) {
            Ok(blurred) => blurred,
            Err((bounds, blocks)) => {
                notes.add(FEATHER, name.to_owned());
                (bounds, blocks)
            }
        }
    } else {
        (bounds, blocks)
    };
    LayerMask::from_tiles(
        outside,
        is_enabled,
        DocumentVector::new(bounds.left, bounds.top),
        blocks,
    )
}

type MaskTiles = Vec<(TileGridPoint, MaskBlock)>;

fn blur(
    bounds: Bounds,
    blocks: MaskTiles,
    outside: u8,
    feather: f64,
) -> Result<(Bounds, MaskTiles), (Bounds, MaskTiles)> {
    let size = RASTER_TILE_SIZE;
    let mut used = Bounds {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    for (point, _) in &blocks {
        used = used.union(Bounds {
            left: bounds.left + point.x * size as i32,
            top: bounds.top + point.y * size as i32,
            right: bounds.left + (point.x + 1) * size as i32,
            bottom: bounds.top + (point.y + 1) * size as i32,
        });
    }
    let reach = 3 * feather.ceil() as i32;
    let grown = Bounds {
        left: used.left - reach,
        top: used.top - reach,
        right: used.right + reach,
        bottom: used.bottom + reach,
    };
    let (width, height) = (grown.width(), grown.height());
    if width.saturating_mul(height) > MAX_FEATHER_PIXELS {
        return Err((bounds, blocks));
    }
    let mut values = vec![outside as f32; width * height];
    for (point, block) in &blocks {
        let left = (bounds.left + point.x * size as i32 - grown.left) as usize;
        let top = (bounds.top + point.y * size as i32 - grown.top) as usize;
        for y in 0..size {
            let row = (top + y) * width + left;
            for x in 0..size {
                values[row + x] = block[y * size + x] as f32;
            }
        }
    }
    let half = feather;
    let mut line = Vec::new();
    for _ in 0..3 {
        for y in 0..height {
            line.clear();
            line.extend_from_slice(&values[y * width..(y + 1) * width]);
            box_pass(
                &line,
                &mut values[y * width..(y + 1) * width],
                half,
                outside as f32,
            );
        }
    }
    let mut column = vec![0f32; height];
    let mut output = vec![0f32; height];
    for x in 0..width {
        for y in 0..height {
            column[y] = values[y * width + x];
        }
        for _ in 0..3 {
            box_pass(&column, &mut output, half, outside as f32);
            column.copy_from_slice(&output);
        }
        for y in 0..height {
            values[y * width + x] = column[y];
        }
    }
    let mut tiles = Vec::new();
    for tile_y in 0..height.div_ceil(size) {
        for tile_x in 0..width.div_ceil(size) {
            let mut block: MaskBlock = [outside; RASTER_TILE_PIXEL_COUNT];
            for y in 0..size.min(height - tile_y * size) {
                for x in 0..size.min(width - tile_x * size) {
                    let value = values[(tile_y * size + y) * width + tile_x * size + x];
                    block[y * size + x] = value.round().clamp(0., 255.) as u8;
                }
            }
            if block.iter().any(|value| *value != outside) {
                tiles.push((TileGridPoint::new(tile_x as i32, tile_y as i32), block));
            }
        }
    }
    Ok((grown, tiles))
}

fn box_pass(input: &[f32], output: &mut [f32], half: f64, outside: f32) {
    let count = input.len();
    let mut cumulative = Vec::with_capacity(count + 1);
    let mut sum = 0f64;
    cumulative.push(0f64);
    for value in input {
        sum += *value as f64;
        cumulative.push(sum);
    }
    let integral = |position: f64| -> f64 {
        if position <= 0. {
            return position * outside as f64;
        }
        if position >= count as f64 {
            return cumulative[count] + (position - count as f64) * outside as f64;
        }
        let cell = position.floor() as usize;
        let fraction = position - cell as f64;
        cumulative[cell] + fraction * (cumulative[cell + 1] - cumulative[cell])
    };
    for (index, value) in output.iter_mut().enumerate() {
        let center = index as f64 + 0.5;
        *value = ((integral(center + half) - integral(center - half)) / (2. * half)) as f32;
    }
}

fn composite(source: &Source) -> Option<Layer> {
    let psd = source.psd;
    let header = &psd.header;
    let image = psd.image_data.as_ref()?;
    let channel = |index: usize| match image.rows(header, index) {
        Ok(rows) => Some(rows),
        Err(error) => {
            eprintln!("PSD 합성 이미지 읽기 실패: {error}");
            None
        }
    };
    let color: Vec<Channel> = (0..source.plan.mode.channels())
        .map(|index| Channel::new(channel(index)))
        .collect();
    if color.iter().all(|channel| !channel.is_present()) {
        return None;
    }
    let alpha = Channel::new(psd.transparency_index().and_then(channel));
    let unmatte = alpha.is_present();
    let mut pixels = Pixels {
        plan: &source.plan,
        width: header.width as usize,
        height: header.height as usize,
        color,
        alpha,
        unmatte,
    };
    let cel = pixels.decode(DocumentVector::zero());
    Some(Layer::new(
        COMPOSITE_LAYER.into(),
        LayerKind::Raster(single_raster(cel, source.plan.wide)),
    ))
}

fn widen(cel: RasterCel<Bgra8>, wide: bool) -> AnyCel {
    if wide { AnyCel::from(cel.convert::<Bgra16>()) } else { AnyCel::from(cel) }
}

fn single_raster(cel: Option<AnyCel>, wide: bool) -> AnyRaster {
    fn span<P: Color>(cel: Option<AnyCel>) -> AnyRaster {
        Raster::new(vec![RasterSpan::new(NonZeroU32::MIN, cel.and_then(P::take_cel))]).into()
    }
    if wide { span::<Bgra16>(cel) } else { span::<Bgra8>(cel) }
}

#[cfg(test)]
mod tests {
    use studio_core::{pixel::{Bgra16, Depth}, projection::project_tile, space::ProjectionTilePoint};

    fn wide_psd(width: u32, height: u32, value: impl Fn(usize, u32, u32) -> u16) -> Vec<u8> {
        let mut bytes = b"8BPS".to_vec();
        bytes.extend(1u16.to_be_bytes());
        bytes.extend([0; 6]);
        bytes.extend(3u16.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.extend(width.to_be_bytes());
        bytes.extend(16u16.to_be_bytes());
        bytes.extend(3u16.to_be_bytes());
        bytes.extend([0; 12]);
        bytes.extend(0u16.to_be_bytes());
        for channel in 0..3 {
            for y in 0..height {
                for x in 0..width {
                    bytes.extend(value(channel, x, y).to_be_bytes());
                }
            }
        }
        bytes
    }

    #[test]
    fn sixteen_bit_psd_opens_as_sixteen_bit_document() {
        let value = |channel: usize, x: u32, y: u32| (x * 701 + y * 13 + channel as u32 * 9001) as u16;
        let path = std::env::temp_dir().join("studio-wide-test.psd");
        std::fs::write(&path, wide_psd(90, 20, value)).unwrap();
        let (document, _) = super::open(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(document.depth(), Depth::Sixteen);
        let tile = project_tile::<Bgra16>(&document, ProjectionTilePoint::new(0, 0)).unwrap();
        let size = studio_core::projection::PROJECTION_TILE_SIZE;
        let pixel = tile.pixels()[7 * size + 37];
        assert_eq!([pixel.r, pixel.g, pixel.b, pixel.a], [value(0, 37, 7), value(1, 37, 7), value(2, 37, 7), 65535]);
    }
}
