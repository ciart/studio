use std::num::NonZeroU32;

use crate::{
    tile_store::TileHash,
    layer::{
        Group, Layer, LayerId, LayerKind,
        adjustment::Adjustment,
        blend::BlendMode,
        effects::LayerEffects,
    },
    pixel::Bgra8,
    selection::Selection,
    symmetry::Symmetry,
    space::{DocumentPoint, TileGridPoint},
    stroke::StrokeColor,
    brush::BrushSettings,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct Participant(pub u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct ActionId(pub u32);

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Operation {
    pub author: Participant,
    pub action: ActionId,
    pub kind: OperationKind,
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum OperationKind {
    AddLayer {
        id: LayerId,
        parent: Option<LayerId>,
        above: Option<LayerId>,
        layer: NewLayer,
    },
    RemoveLayer {
        id: LayerId,
    },
    MoveLayer {
        id: LayerId,
        parent: Option<LayerId>,
        above: Option<LayerId>,
    },
    SetLayer {
        id: LayerId,
        change: LayerChange,
    },
    PasteLayer {
        id: LayerId,
        parent: Option<LayerId>,
        above: Option<LayerId>,
        layer: NewLayer,
        frame: u32,
        offset: (i32, i32),
        tiles: Vec<(TileGridPoint, TileHash)>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        packs: Vec<String>,
    },
    SetFrameCount(u32),
    Stroke(StrokeOperation),
    MoveCel {
        layer: LayerId,
        frame: u32,
        offset: (i32, i32),
    },
    Fill(FillOperation),
    Transform(TransformOperation),
    Liquify(LiquifyOperation),
    DuplicateLayer {
        source: LayerId,
        id: LayerId,
        name: String,
    },
    MergeDown {
        layer: LayerId,
        below: LayerId,
    },
    MergeGroup {
        group: LayerId,
        id: LayerId,
        layers: Vec<LayerId>,
    },
    ResizeCanvas {
        width: u32,
        height: u32,
        offset: (i32, i32),
    },
    InsertFrame {
        at: u32,
    },
    RemoveFrame {
        at: u32,
    },
    NewCel {
        layer: LayerId,
        frame: u32,
    },
    DeleteCel {
        layer: LayerId,
        frame: u32,
    },
    SetCelLength {
        layer: LayerId,
        frame: u32,
        length: NonZeroU32,
    },
    AddMask {
        layer: LayerId,
    },
    RemoveMask {
        layer: LayerId,
    },
    ApplyMask {
        layer: LayerId,
    },
    Undo,
    Redo,
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FillOperation {
    pub layer: LayerId,
    pub frame: u32,
    pub seed: (i32, i32),
    pub color: StrokeColor,
    pub tolerance: u8,
    pub reference: Vec<LayerId>,
    pub gap: u8,
    pub selection: Option<Selection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symmetry: Option<Symmetry>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TransformFilter {
    Nearest,
    #[default]
    Bilinear,
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TransformOperation {
    pub layer: LayerId,
    pub frame: u32,
    pub selection: Option<Selection>,
    pub matrix: [f64; 6],
    pub filter: TransformFilter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symmetry: Option<Symmetry>,
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum LiquifyOperation {
    Begin {
        layer: LayerId,
        frame: u32,
        size: f64,
        strength: f64,
    },
    Samples(Vec<DocumentPoint>),
    End,
    Cancel,
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum LayerChange {
    Name(String),
    Visible(bool),
    Locked(bool),
    Opacity(u8),
    Blend(BlendMode),
    Clipped(bool),
    PassThrough(bool),
    MaskEnabled(bool),
    Adjustment(Adjustment),
    Effects(LayerEffects),
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum NewLayerKind {
    Raster { length: NonZeroU32 },
    Group,
    Solid(Bgra8),
    Adjustment(Adjustment),
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NewLayer {
    pub name: String,
    pub kind: NewLayerKind,
    pub is_visible: bool,
    pub is_locked: bool,
    pub opacity: u8,
    pub blend_mode: BlendMode,
    pub is_clipped: bool,
    #[serde(default, skip_serializing_if = "LayerEffects::is_empty")]
    pub effects: LayerEffects,
}

impl NewLayer {
    pub fn new(name: String, kind: NewLayerKind) -> Self {
        Self {
            name,
            kind,
            is_visible: true,
            is_locked: false,
            opacity: 255,
            blend_mode: BlendMode::Normal,
            is_clipped: false,
            effects: LayerEffects::default(),
        }
    }

    pub(crate) fn build(&self, depth: crate::pixel::Depth) -> Layer {
        let kind = match self.kind {
            NewLayerKind::Raster { length } => LayerKind::Raster(crate::layer::raster::AnyRaster::empty(depth, length)),
            NewLayerKind::Group => LayerKind::Group(Group::new()),
            NewLayerKind::Solid(color) => LayerKind::Solid(color),
            NewLayerKind::Adjustment(ref adjustment) => LayerKind::Adjustment(crate::layer::adjustment::AdjustmentLayer::new(adjustment.clone())),
        };
        let mut layer = Layer::new(self.name.clone(), kind);
        layer.set_visible(self.is_visible);
        layer.set_locked(self.is_locked);
        layer.set_opacity(self.opacity);
        layer.set_blend_mode(self.blend_mode);
        layer.set_clipped(self.is_clipped);
        layer.set_effects(self.effects.clone());
        layer
    }
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum StrokeOperation {
    Begin {
        layer: LayerId,
        frame: u32,
        brush: BrushSettings,
        color: StrokeColor,
        opacity: u8,
        selection: Option<Selection>,
        mask: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        symmetry: Option<Symmetry>,
    },
    Samples(Vec<StrokeSample>),
    End,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StrokeSample {
    pub position: DocumentPoint,
    pub pressure: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejected;

const FORMAT: [u8; 2] = [0xfe, 0x01];

pub fn encode(operations: &[Operation]) -> Vec<u8> {
    let mut bytes = FORMAT.to_vec();
    match rmp_serde::encode::write(&mut bytes, operations) {
        Ok(()) => bytes,
        Err(_) => Vec::new(),
    }
}

pub fn decode(bytes: &[u8]) -> Option<Vec<Operation>> {
    match bytes.strip_prefix(&FORMAT[..]) {
        Some(body) => rmp_serde::from_slice(body).ok(),
        None => postcard::from_bytes(bytes).ok(),
    }
}
