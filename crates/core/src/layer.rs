use crate::{
    layer::{
        adjustment::AdjustmentLayer,
        blend::BlendMode,
        effects::{EffectState, LayerEffects},
        raster::AnyRaster,
    },
    pixel::Bgra8,
};

pub mod adjustment;
pub mod blend;
pub mod effects;
pub mod mask;
pub mod raster;

pub use mask::LayerMask;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct LayerId(pub u64);

impl LayerId {
    pub fn new(participant: u32, sequence: u32) -> Self {
        Self((participant as u64) << 32 | sequence as u64)
    }

    pub fn participant(self) -> u32 {
        (self.0 >> 32) as u32
    }

    pub fn sequence(self) -> u32 {
        self.0 as u32
    }
}

pub struct Layer {
    name: String,
    is_visible: bool,
    is_locked: bool,
    opacity: u8,
    blend_mode: BlendMode,
    is_clipped: bool,
    mask: Option<LayerMask>,
    kind: LayerKind,
    effects: Option<Box<EffectState>>,
}

impl Layer {
    pub fn new(name: String, kind: LayerKind) -> Self {
        Self {
            name,
            is_visible: true,
            is_locked: false,
            opacity: 255,
            blend_mode: BlendMode::Normal,
            is_clipped: false,
            mask: None,
            kind,
            effects: None,
        }
    }

    pub fn with_mask(mut self, mask: LayerMask) -> Self {
        self.mask = Some(mask);
        self
    }

    pub fn mask(&self) -> Option<&LayerMask> {
        self.mask.as_ref()
    }

    pub(crate) fn mask_mut(&mut self) -> Option<&mut LayerMask> {
        self.mask.as_mut()
    }

    pub fn active_mask(&self) -> Option<&LayerMask> {
        self.mask.as_ref().filter(|mask| mask.is_enabled())
    }

    pub(crate) fn replace_mask(&mut self, mask: Option<LayerMask>) -> Option<LayerMask> {
        std::mem::replace(&mut self.mask, mask)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn set_name(&mut self, name: String) {
        self.name = name;
    }

    pub fn is_visible(&self) -> bool {
        self.is_visible
    }

    pub fn set_visible(&mut self, is_visible: bool) {
        self.is_visible = is_visible;
    }

    pub fn is_locked(&self) -> bool {
        self.is_locked
    }

    pub fn set_locked(&mut self, is_locked: bool) {
        self.is_locked = is_locked;
    }

    pub fn opacity(&self) -> u8 {
        self.opacity
    }

    pub fn set_opacity(&mut self, opacity: u8) {
        self.opacity = opacity;
    }

    pub fn blend_mode(&self) -> BlendMode {
        self.blend_mode
    }

    pub fn set_blend_mode(&mut self, blend_mode: BlendMode) {
        self.blend_mode = blend_mode;
    }

    pub fn is_clipped(&self) -> bool {
        self.is_clipped
    }

    pub fn set_clipped(&mut self, is_clipped: bool) {
        self.is_clipped = is_clipped;
    }

    pub fn effects(&self) -> Option<&LayerEffects> {
        self.effects.as_deref().map(EffectState::settings)
    }

    pub(crate) fn effect_state(&self) -> Option<&EffectState> {
        self.effects.as_deref()
    }

    pub(crate) fn effect_state_mut(&mut self) -> Option<&mut EffectState> {
        self.effects.as_deref_mut()
    }

    pub(crate) fn active_effects(&self) -> Option<&EffectState> {
        self.effects
            .as_deref()
            .filter(|state| state.settings().is_active() && !matches!(self.kind, LayerKind::Adjustment(_)))
    }

    pub fn fill_opacity(&self) -> u8 {
        self.effects().map_or(255, |effects| effects.fill_opacity)
    }

    pub fn set_effects(&mut self, effects: LayerEffects) {
        self.effects = (!effects.is_empty()).then(|| Box::new(EffectState::new(effects)));
    }

    pub fn with_effects(mut self, effects: LayerEffects) -> Self {
        self.set_effects(effects);
        self
    }

    pub fn kind(&self) -> &LayerKind {
        &self.kind
    }

    pub fn kind_mut(&mut self) -> &mut LayerKind {
        &mut self.kind
    }
}

pub enum LayerKind {
    Raster(AnyRaster),
    Group(Group),
    Solid(Bgra8),
    Adjustment(AdjustmentLayer),
}

pub struct Group {
    children: Vec<LayerId>,
    is_pass_through: bool,
}

impl Group {
    pub fn new() -> Self {
        Self {
            children: Vec::new(),
            is_pass_through: true,
        }
    }

    pub fn children(&self) -> &[LayerId] {
        &self.children
    }

    pub fn is_pass_through(&self) -> bool {
        self.is_pass_through
    }

    pub fn set_pass_through(&mut self, is_pass_through: bool) {
        self.is_pass_through = is_pass_through;
    }

    pub(crate) fn children_mut(&mut self) -> &mut Vec<LayerId> {
        &mut self.children
    }
}
