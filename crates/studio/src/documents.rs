use std::num::NonZeroU32;

use gpui::{App, AppContext as _, BorrowAppContext as _, Entity, EventEmitter, Global};
use studio_core::{
    document::{Document, DocumentEvent},
    layer::{
        Group, Layer, LayerKind,
        raster::{RASTER_TILE_SIZE, Raster, RasterCel, RasterSpan},
    },
    pixel::Bgra8,
    space::{DocumentSize, DocumentVector, TileGridPoint},
};

pub struct DocumentChanged(pub DocumentEvent);

impl EventEmitter<DocumentChanged> for Document {}

pub fn edit_document<R>(
    document: &Entity<Document>,
    cx: &mut App,
    edit: impl FnOnce(&mut Document) -> R,
) -> R {
    document.update(cx, |document, cx| {
        let result = edit(document);
        let events = document.take_events();
        if !events.is_empty() {
            for event in events {
                cx.emit(DocumentChanged(event));
            }
            cx.notify();
        }
        result
    })
}

pub struct DocumentManager {
    documents: Vec<Entity<Document>>,
    active: Option<Entity<Document>>,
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

    pub fn close(&mut self, document: &Entity<Document>) {
        self.documents.retain(|open| open != document);
        if self.active.as_ref() == Some(document) {
            self.active = self.documents.last().cloned();
        }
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
    });
    cx.update_global(|manager: &mut DocumentManager, cx| {
        manager.open(demo_document(), cx);
    });
}

fn demo_document() -> Document {
    let mut document = Document::new("Demo".into(), DocumentSize::new(2000, 1500));
    document.set_frame_count(3);

    let mut base = Raster::new(Vec::new());
    for frame in 0..3 {
        let mut cel = RasterCel::new();
        for y in 120..900 {
            for x in 120..1000 {
                let pixel = Bgra8 {
                    b: ((y - 120) * 255 / 780) as u8,
                    g: 96,
                    r: ((x - 120) * 255 / 880) as u8,
                    a: 255,
                };
                put_pixel(&mut cel, x, y, pixel);
            }
        }
        let (centre_x, centre_y, radius) = (1450, 450 + 300 * frame, 350);
        for y in centre_y - radius..centre_y + radius {
            for x in centre_x - radius..centre_x + radius {
                let (dx, dy) = (x - centre_x, y - centre_y);
                if dx * dx + dy * dy <= radius * radius {
                    put_pixel(&mut cel, x, y, Bgra8 { b: 40, g: 200, r: 250, a: 128 });
                }
            }
        }
        base.push_span(RasterSpan::new(NonZeroU32::MIN, Some(cel)));
    }
    document.add_layer(Layer::new("A".into(), LayerKind::Raster(base)), None, 0);

    let group = document.add_layer(
        Layer::new("Group".into(), LayerKind::Group(Group::new())),
        None,
        1,
    );
    let mut overlay = RasterCel::new();
    overlay.set_offset(DocumentVector::new(37, 21));
    for y in 600..1300 {
        for x in 300..1500 {
            put_pixel(&mut overlay, x, y, Bgra8 { b: 220, g: 120, r: 30, a: 255 });
        }
    }
    let overlay = Raster::new(vec![
        RasterSpan::new(NonZeroU32::MIN, None),
        RasterSpan::new(NonZeroU32::new(2).unwrap(), Some(overlay)),
    ]);
    let mut layer = Layer::new("B".into(), LayerKind::Raster(overlay));
    layer.set_opacity(180);
    if let Some(overlay) = document.add_layer(layer, group, 0) {
        document.set_active_layer(overlay);
    }

    document
}

fn put_pixel(raster: &mut RasterCel<Bgra8>, x: i32, y: i32, pixel: Bgra8) {
    let size = RASTER_TILE_SIZE as i32;
    let tile = TileGridPoint::new(x.div_euclid(size), y.div_euclid(size));
    let index = (y.rem_euclid(size) * size + x.rem_euclid(size)) as usize;
    raster.pixels_mut(tile)[index] = pixel;
}
