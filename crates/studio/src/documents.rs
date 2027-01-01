use std::{
    collections::HashMap,
    num::NonZeroU32,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};

use gpui::{App, AppContext as _, Entity, EntityId, EventEmitter, Global, actions};
use studio_core::{
    color_space::ColorSpace,
    document::{Document, DocumentEvent},
    operation::OperationKind,
    layer::{
        Layer, LayerKind,
        raster::{AnyRaster, Raster, RasterCel, RasterSpan, RasterTile},
    },
    pixel::{Bgra8, Bgra16, Color, Depth},
    space::DocumentSize,
};

actions!(studio, [Undo, Redo]);

pub struct DocumentChanged(pub DocumentEvent);

impl EventEmitter<DocumentChanged> for Document {}

pub fn edit_document<R>(
    document: &Entity<Document>,
    cx: &mut App,
    edit: impl FnOnce(&mut Document) -> R,
) -> R {
    let (result, outbox) = document.update(cx, |document, cx| {
        let result = edit(document);
        let outbox = document.take_outbox();
        let events = document.take_events();
        if !events.is_empty() {
            for event in events {
                cx.emit(DocumentChanged(event));
            }
            cx.notify();
        }
        (result, outbox)
    });
    if !outbox.is_empty() {
        crate::room::forward(document, outbox, cx);
    }
    result
}

pub struct DocumentManager {
    documents: Vec<Entity<Document>>,
    active: Option<Entity<Document>>,
    paths: HashMap<EntityId, PathBuf>,
}

impl Global for DocumentManager {}

impl DocumentManager {
    pub fn open(&mut self, mut document: Document, cx: &mut App) -> Entity<Document> {
        document.take_events();
        let document = cx.new(|_| document);
        self.documents.push(document.clone());
        self.active = Some(document.clone());
        document
    }

    pub fn open_file(&mut self, document: Document, path: PathBuf, cx: &mut App) -> Entity<Document> {
        let document = self.open(document, cx);
        self.paths.insert(document.entity_id(), path);
        document
    }

    pub fn find_file(&self, path: &Path) -> Option<Entity<Document>> {
        self.documents
            .iter()
            .find(|document| self.paths.get(&document.entity_id()).is_some_and(|open| open == path))
            .cloned()
    }

    pub fn close(&mut self, document: &Entity<Document>) {
        self.paths.remove(&document.entity_id());
        self.documents.retain(|open| open != document);
        if self.active.as_ref() == Some(document) {
            self.active = self.documents.last().cloned();
        }
    }

    pub fn path(&self, document: &Entity<Document>) -> Option<PathBuf> {
        self.paths.get(&document.entity_id()).cloned()
    }

    pub fn documents(&self) -> &[Entity<Document>] {
        &self.documents
    }

    pub fn active(&self) -> Option<Entity<Document>> {
        self.active.clone()
    }

    pub fn set_active(&mut self, document: &Entity<Document>) {
        if self.documents.contains(document) {
            self.active = Some(document.clone());
        }
    }
}

pub fn init(cx: &mut App) {
    cx.set_global(DocumentManager {
        documents: Vec::new(),
        active: None,
        paths: HashMap::new(),
    });
    cx.on_action(|_: &Undo, cx| submit_to_active(OperationKind::Undo, cx));
    cx.on_action(|_: &Redo, cx| submit_to_active(OperationKind::Redo, cx));
}

fn submit_to_active(kind: OperationKind, cx: &mut App) {
    if let Some(document) = cx.global::<DocumentManager>().active() {
        edit_document(&document, cx, |document| document.submit(kind));
    }
}

pub fn blank_document(title: String, size: DocumentSize, color_space: ColorSpace, depth: Depth, ppi: f64) -> Document {
    let mut builder = Document::builder(title, size);
    builder.set_color_space(color_space);
    builder.set_depth(depth);
    builder.set_ppi(ppi);
    let raster = AnyRaster::empty(depth, NonZeroU32::MIN);
    let layer = builder.add_layer(
        Layer::new("Layer 1".into(), LayerKind::Raster(raster)),
        None,
        0,
    );
    let mut document = builder.build();
    if let Some(layer) = layer {
        document.set_active_layer(layer);
    }
    document
}

fn tiles_raster<P: Color>(tiles: Vec<crate::image_tiles::Tile>) -> AnyRaster {
    let mut cel = RasterCel::<P>::new();
    for (point, pixels) in tiles {
        if let Some(pixels) = P::from_tile_pixels(&pixels) {
            cel.set_tile(point, RasterTile::Pixels(pixels));
        }
    }
    Raster::new(vec![RasterSpan::new(NonZeroU32::MIN, Some(cel))]).into()
}

pub fn image_document(path: &Path) -> Result<Document> {
    let file = std::fs::File::open(path).with_context(|| format!("{} 열기 실패", path.display()))?;
    let decoded = crate::image_tiles::decode(
        std::io::BufReader::new(file),
        image::ImageFormat::from_path(path).ok(),
        true,
        true,
        None,
    )
    .with_context(|| format!("{} 읽기 실패", path.display()))?;
    let title = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".into());
    let mut builder = Document::builder(title, DocumentSize::new(decoded.width, decoded.height));
    builder.set_color_space(decoded.color_space);
    builder.set_depth(decoded.depth);
    if let Some(ppi) = crate::unit::png_ppi(path) {
        builder.set_ppi(ppi);
    }
    let raster = match decoded.depth {
        Depth::Eight => tiles_raster::<Bgra8>(decoded.tiles),
        Depth::Sixteen => tiles_raster::<Bgra16>(decoded.tiles),
    };
    let layer_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Layer 1".into());
    let layer = builder.add_layer(Layer::new(layer_name, LayerKind::Raster(raster)), None, 0);
    let mut document = builder.build();
    if let Some(layer) = layer {
        document.set_active_layer(layer);
    }
    Ok(document)
}
