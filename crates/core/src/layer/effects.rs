use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde::{Deserialize, Serialize};

use crate::layer::{adjustment::GradientStop, blend::BlendMode};

pub mod coverage;
pub mod gradient;

pub use gradient::GradientTable;

pub const MAX_SIZE: u16 = 250;
pub const MAX_DISTANCE: u16 = 30000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerEffects {
    pub enabled: bool,
    pub fill_opacity: u8,
    pub effects: Vec<Effect>,
}

impl Default for LayerEffects {
    fn default() -> Self {
        Self {
            enabled: true,
            fill_opacity: 255,
            effects: Vec::new(),
        }
    }
}

impl LayerEffects {
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty() && self.fill_opacity == 255
    }

    pub fn is_active(&self) -> bool {
        self.enabled && self.effects.iter().any(Effect::is_active)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Effect {
    pub enabled: bool,
    pub blend_mode: BlendMode,
    pub opacity: u8,
    pub kind: EffectKind,
}

impl Effect {
    pub fn new(kind: EffectKind) -> Self {
        let (blend_mode, opacity) = match kind {
            EffectKind::DropShadow(_) | EffectKind::InnerShadow(_) => (BlendMode::Multiply, 191),
            EffectKind::OuterGlow(_) | EffectKind::InnerGlow(_) => (BlendMode::Screen, 191),
            _ => (BlendMode::Normal, 255),
        };
        Self {
            enabled: true,
            blend_mode,
            opacity,
            kind,
        }
    }

    pub fn is_active(&self) -> bool {
        self.enabled && self.opacity > 0
    }

    pub fn defaults() -> Vec<Effect> {
        EffectKind::defaults().into_iter().map(Effect::new).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectKind {
    DropShadow(Shadow),
    OuterGlow(Glow),
    InnerShadow(Shadow),
    InnerGlow(Glow),
    ColorOverlay([u8; 3]),
    GradientOverlay(GradientFill),
    Stroke(Stroke),
}

impl EffectKind {
    pub fn defaults() -> Vec<EffectKind> {
        vec![
            EffectKind::Stroke(Stroke::default()),
            EffectKind::InnerShadow(Shadow::default()),
            EffectKind::InnerGlow(Glow::inner()),
            EffectKind::ColorOverlay([255, 0, 0]),
            EffectKind::GradientOverlay(GradientFill::default()),
            EffectKind::OuterGlow(Glow::default()),
            EffectKind::DropShadow(Shadow::default()),
        ]
    }

    pub fn name(&self) -> &'static str {
        match self {
            EffectKind::DropShadow(_) => "Drop Shadow",
            EffectKind::OuterGlow(_) => "Outer Glow",
            EffectKind::InnerShadow(_) => "Inner Shadow",
            EffectKind::InnerGlow(_) => "Inner Glow",
            EffectKind::ColorOverlay(_) => "Color Overlay",
            EffectKind::GradientOverlay(_) => "Gradient Overlay",
            EffectKind::Stroke(_) => "Stroke",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shadow {
    pub color: [u8; 3],
    pub angle: i16,
    pub distance: u16,
    pub spread: u8,
    pub size: u16,
    pub knocks_out: bool,
}

impl Default for Shadow {
    fn default() -> Self {
        Self {
            color: [0, 0, 0],
            angle: 120,
            distance: 5,
            spread: 0,
            size: 5,
            knocks_out: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GlowSource {
    #[default]
    Edge,
    Center,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Glow {
    pub color: [u8; 3],
    pub spread: u8,
    pub size: u16,
    pub range: u8,
    pub source: GlowSource,
}

impl Default for Glow {
    fn default() -> Self {
        Self {
            color: [255, 255, 190],
            spread: 0,
            size: 5,
            range: 50,
            source: GlowSource::Edge,
        }
    }
}

impl Glow {
    pub fn inner() -> Self {
        Self::default()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StrokePosition {
    #[default]
    Outside,
    Inside,
    Center,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stroke {
    pub color: [u8; 3],
    pub size: u16,
    pub position: StrokePosition,
}

impl Default for Stroke {
    fn default() -> Self {
        Self {
            color: [0, 0, 0],
            size: 3,
            position: StrokePosition::Outside,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GradientStyle {
    #[default]
    Linear,
    Radial,
    Angle,
    Reflected,
    Diamond,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpacityStop {
    pub location: u16,
    pub midpoint: u8,
    pub opacity: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GradientFill {
    pub stops: Vec<GradientStop>,
    pub opacity_stops: Vec<OpacityStop>,
    pub style: GradientStyle,
    pub angle: i16,
    pub scale: u16,
    pub reversed: bool,
    pub offset: [i16; 2],
    pub bounds: Option<[i32; 4]>,
}

impl GradientFill {
    pub const LOCATION_MAX: u16 = 4096;
}

impl Default for GradientFill {
    fn default() -> Self {
        Self {
            stops: vec![
                GradientStop {
                    location: 0,
                    midpoint: 50,
                    color: [0, 0, 0],
                },
                GradientStop {
                    location: Self::LOCATION_MAX,
                    midpoint: 50,
                    color: [255, 255, 255],
                },
            ],
            opacity_stops: vec![
                OpacityStop {
                    location: 0,
                    midpoint: 50,
                    opacity: 255,
                },
                OpacityStop {
                    location: Self::LOCATION_MAX,
                    midpoint: 50,
                    opacity: 255,
                },
            ],
            style: GradientStyle::Linear,
            angle: 90,
            scale: 100,
            reversed: false,
            offset: [0, 0],
            bounds: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Footprint {
    pub shift: (i32, i32),
    pub grow: i32,
}

pub(crate) fn shadow_offset(shadow: &Shadow) -> (f64, f64) {
    let distance = shadow.distance.min(MAX_DISTANCE) as f64;
    let theta = (shadow.angle as f64).to_radians();
    (-distance * libm::cos(theta), distance * libm::sin(theta))
}

pub(crate) fn fixed_offset(shadow: &Shadow, level: u32) -> (i32, i32) {
    let (dx, dy) = shadow_offset(shadow);
    let scale = 256. / (1u32 << level) as f64;
    (libm::round(dx * scale) as i32, libm::round(dy * scale) as i32)
}

pub(crate) fn shadow_radii(size: u16, spread: u8, level: u32) -> (i32, [i32; 3]) {
    let size = size.min(MAX_SIZE) as i32;
    let grow = size * spread.min(100) as i32;
    let grow = ((grow << 8) / 100) >> level;
    let rest = ((size << 8) >> level) - grow;
    (grow, coverage::box_radii(rest))
}

impl Effect {
    pub(crate) fn footprint(&self, level: u32) -> Footprint {
        let whole = |fixed: i32| (fixed + 255) >> 8;
        match &self.kind {
            EffectKind::DropShadow(shadow) | EffectKind::InnerShadow(shadow) => {
                let (grow, radii) = shadow_radii(shadow.size, shadow.spread, level);
                let (dx, dy) = fixed_offset(shadow, level);
                Footprint {
                    shift: (dx >> 8, dy >> 8),
                    grow: whole(grow) + radii.iter().sum::<i32>() + 3,
                }
            }
            EffectKind::OuterGlow(glow) | EffectKind::InnerGlow(glow) => {
                let (grow, radii) = shadow_radii(glow.size, glow.spread, level);
                Footprint {
                    shift: (0, 0),
                    grow: whole(grow) + radii.iter().sum::<i32>() + 2,
                }
            }
            EffectKind::Stroke(stroke) => Footprint {
                shift: (0, 0),
                grow: whole((stroke.size.min(MAX_SIZE) as i32) << 8 >> level) + 2,
            },
            EffectKind::ColorOverlay(_) | EffectKind::GradientOverlay(_) => Footprint {
                shift: (0, 0),
                grow: 0,
            },
        }
    }
}

impl LayerEffects {
    pub fn footprints(&self) -> Vec<Footprint> {
        if !self.is_active() {
            return Vec::new();
        }
        let mut footprints = vec![Footprint {
            shift: (0, 0),
            grow: 0,
        }];
        for effect in self.effects.iter().filter(|effect| effect.is_active()) {
            let footprint = effect.footprint(0);
            if let Some(same) = footprints.iter_mut().find(|known| known.shift == footprint.shift) {
                same.grow = same.grow.max(footprint.grow);
            } else {
                footprints.push(footprint);
            }
            if matches!(effect.kind, EffectKind::DropShadow(_) | EffectKind::InnerShadow(_)) {
                footprints[0].grow = footprints[0].grow.max(1);
            }
        }
        footprints
    }
}

#[cfg(target_os = "ios")]
const PLANE_BUDGET: usize = 96 << 20;
#[cfg(not(target_os = "ios"))]
const PLANE_BUDGET: usize = 384 << 20;

static PLANE_BYTES: AtomicUsize = AtomicUsize::new(0);

pub const BLOCK_TILES: i32 = 4;

pub(crate) struct Planes {
    pub(crate) planes: Vec<Option<Vec<u8>>>,
}

impl Planes {
    fn bytes(&self) -> usize {
        self.planes.iter().flatten().map(Vec::len).sum()
    }
}

#[derive(Default)]
struct PlaneCache {
    blocks: HashMap<(u32, i32, i32), Arc<Planes>>,
    levels: u32,
    bytes: usize,
}

impl PlaneCache {
    fn release(&mut self, bytes: usize) {
        self.bytes -= bytes;
        PLANE_BYTES.fetch_sub(bytes, Ordering::Relaxed);
    }

    fn remove(&mut self, key: (u32, i32, i32)) {
        if let Some(planes) = self.blocks.remove(&key) {
            self.release(planes.bytes());
        }
    }

    fn clear(&mut self) {
        let bytes = self.bytes;
        self.blocks.clear();
        self.levels = 0;
        self.release(bytes);
    }
}

impl Drop for PlaneCache {
    fn drop(&mut self) {
        self.clear();
    }
}

pub struct EffectState {
    settings: LayerEffects,
    footprints: Vec<Footprint>,
    gradients: Vec<Option<GradientTable>>,
    cache: Mutex<PlaneCache>,
}

impl EffectState {
    pub fn new(settings: LayerEffects) -> Self {
        let footprints = settings.footprints();
        let gradients = settings
            .effects
            .iter()
            .map(|effect| match &effect.kind {
                EffectKind::GradientOverlay(fill) => Some(GradientTable::new(fill)),
                _ => None,
            })
            .collect();
        Self {
            settings,
            footprints,
            gradients,
            cache: Mutex::new(PlaneCache::default()),
        }
    }

    pub fn settings(&self) -> &LayerEffects {
        &self.settings
    }

    pub fn footprints(&self) -> &[Footprint] {
        &self.footprints
    }

    pub(crate) fn gradient(&self, index: usize) -> Option<&GradientTable> {
        self.gradients.get(index)?.as_ref()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PlaneCache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn cached(&self, key: (u32, i32, i32)) -> Option<Arc<Planes>> {
        self.lock().blocks.get(&key).cloned()
    }

    pub(crate) fn store(&self, key: (u32, i32, i32), planes: Arc<Planes>) {
        let bytes = planes.bytes();
        if PLANE_BYTES
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                (used + bytes <= PLANE_BUDGET).then_some(used + bytes)
            })
            .is_err()
        {
            return;
        }
        let mut cache = self.lock();
        cache.bytes += bytes;
        cache.levels |= 1 << key.0;
        if let Some(previous) = cache.blocks.insert(key, planes) {
            cache.release(previous.bytes());
        }
    }

    pub(crate) fn invalidate(&mut self, points: &std::collections::HashSet<crate::space::ProjectionTilePoint>) {
        let cache = self.cache.get_mut().unwrap_or_else(PoisonError::into_inner);
        if cache.blocks.is_empty() {
            return;
        }
        for level in 0..32 {
            if cache.levels & (1 << level) == 0 {
                continue;
            }
            for point in points {
                cache.remove((
                    level,
                    (point.x >> level).div_euclid(BLOCK_TILES),
                    (point.y >> level).div_euclid(BLOCK_TILES),
                ));
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.cache.get_mut().unwrap_or_else(PoisonError::into_inner).clear();
    }

    pub(crate) fn retain_levels(&mut self, levels: &[u32]) {
        let cache = self.cache.get_mut().unwrap_or_else(PoisonError::into_inner);
        let mut released = 0;
        cache.blocks.retain(|(level, _, _), planes| {
            let keep = *level == 0 || levels.contains(level);
            if !keep {
                released += planes.bytes();
            }
            keep
        });
        cache.release(released);
        cache.levels = levels.iter().fold(0, |mask, level| mask | (1 << level)) & cache.levels;
    }
}

impl Clone for EffectState {
    fn clone(&self) -> Self {
        Self::new(self.settings.clone())
    }
}
