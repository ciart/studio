use crate::{
    layer::{blend::BlendMode, raster::Raster},
    pixel::Bgra8,
};

pub mod blend;
pub mod raster;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayerId(pub u64);

impl LayerId {
    pub fn new(participant: u32, sequence: u32) -> Self {
        Self((participant as u64) << 32 | sequence as u64)
    }
}

pub struct Layer {
    name: String,
    is_visible: bool,
    is_locked: bool,
    opacity: u8,
    blend_mode: BlendMode,
    is_clipped: bool,
    kind: LayerKind,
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
            kind,
        }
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

    pub fn kind(&self) -> &LayerKind {
        &self.kind
    }

    pub fn kind_mut(&mut self) -> &mut LayerKind {
        &mut self.kind
    }
}

pub enum LayerKind {
    Raster(Raster<Bgra8>),
    Group(Group),
    Solid(Bgra8),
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
