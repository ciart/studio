use anyhow::Result;
use gpui::{
    Bounds, DevicePixels, Pixels, Point, ShaderProgram, Size, TextureFormat, TextureId, Window,
    WindowId, point, size,
};
use studio_core::{
    document::{Document, TileChange},
    pixel::Bgra8,
    projection::PROJECTION_TILE_SIZE,
    space::ProjectionTilePoint,
};

const TILE: i32 = PROJECTION_TILE_SIZE as i32;
const TEXTURE_STEP: u32 = 1024;
const MAX_TEXTURE_SIZE: u32 = 16384;
const CHECKER_SIZE: f32 = 8.;

pub struct CanvasView {
    programs: [Option<ShaderProgram>; 4],
    split: Point<i32>,
    window: Option<WindowId>,
    generation: Option<u64>,
    rings: Option<Rings>,
    buffer: Vec<u8>,
}

struct Rings {
    grid: Grid,
    current: Ring,
    spare: Ring,
}

#[derive(Clone, Copy)]
struct Grid {
    tiles: Point<i32>,
    split: Point<i32>,
}

struct Ring {
    textures: Vec<TextureId>,
    level: u32,
    slots: Vec<Option<ProjectionTilePoint>>,
}

struct TileRange {
    min: Point<i32>,
    max: Point<i32>,
}

impl CanvasView {
    pub fn new() -> Self {
        let max = MAX_TEXTURE_SIZE as i32 / TILE;
        Self {
            programs: [None, None, None, None],
            split: point(max, max),
            window: None,
            generation: None,
            rings: None,
            buffer: Vec::new(),
        }
    }

    pub fn forget(&mut self, change: &TileChange) {
        let Some(rings) = &mut self.rings else {
            return;
        };
        match change {
            TileChange::All => {
                rings.current.slots.fill(None);
                rings.spare.slots.fill(None);
            }
            TileChange::Tiles(points) => {
                for point in points.iter() {
                    rings.current.forget(rings.grid.tiles, *point);
                    rings.spare.forget(rings.grid.tiles, *point);
                }
            }
        }
    }

    pub fn paint(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        document: &mut Document,
        pan: Point<f32>,
        scale: f32,
    ) -> Result<()> {
        document.update_projection();

        let device = point(
            f32::from(bounds.size.width) * window.scale_factor(),
            f32::from(bounds.size.height) * window.scale_factor(),
        );
        let (needed, clamped) = texture_tiles(document, device, self.split);
        let base = level_for(scale);
        self.ensure_rings(window, needed, base)?;
        let Some(rings) = &mut self.rings else {
            return Ok(());
        };
        let grid = rings.grid;
        let level = if clamped {
            fit_level(document, device, pan, scale, base, grid.tiles)
        } else {
            base
        };

        if rings.current.level != level {
            if rings.spare.level != level {
                rings.spare.reset(level);
            }
            let range = visible_tiles(document, device, pan, scale, level, grid.tiles);
            fill(
                window,
                &mut self.buffer,
                grid,
                &mut rings.spare,
                document,
                &range,
            )?;
            std::mem::swap(&mut rings.current, &mut rings.spare);
        }

        let current = &mut rings.current;
        let range = visible_tiles(document, device, pan, scale, current.level, grid.tiles);
        fill(
            window,
            &mut self.buffer,
            grid,
            current,
            document,
            &range,
        )?;

        let document_size = document.size();
        let params = [
            pan.x,
            pan.y,
            document_size.width as f32,
            document_size.height as f32,
            (range.min.x * TILE) as f32,
            (range.min.y * TILE) as f32,
            (range.max.x * TILE) as f32,
            (range.max.y * TILE) as f32,
            (grid.tiles.x * TILE) as f32,
            (grid.tiles.y * TILE) as f32,
            scale,
            scale * (1u32 << current.level) as f32,
            CHECKER_SIZE * window.scale_factor(),
            0.,
            (grid.split.x * TILE) as f32,
            (grid.split.y * TILE) as f32,
        ];
        let bytes: Vec<u8> = params.iter().flat_map(|value| value.to_ne_bytes()).collect();
        let chunks = grid.chunks();
        let program = self.programs[((chunks.x - 1) + 2 * (chunks.y - 1)) as usize]
            .get_or_insert_with(|| ShaderProgram::new(shader_source(chunks)));
        window.paint_shader(bounds, program, &bytes, &current.textures)
    }

    fn ensure_rings(&mut self, window: &mut Window, needed: Point<i32>, level: u32) -> Result<()> {
        let id = window.window_handle().window_id();
        let generation = window.texture_generation();
        let same = self.window == Some(id) && self.generation == generation;
        let tiles = match &self.rings {
            Some(rings)
                if same && needed.x <= rings.grid.tiles.x && needed.y <= rings.grid.tiles.y =>
            {
                return Ok(());
            }
            Some(rings) => point(
                rings.grid.tiles.x.max(needed.x),
                rings.grid.tiles.y.max(needed.y),
            ),
            None => needed,
        };

        if let Some(rings) = self.rings.take()
            && self.window == Some(id)
        {
            for texture in rings.current.textures.into_iter().chain(rings.spare.textures) {
                window.drop_texture(texture);
            }
        }

        let grid = Grid {
            tiles,
            split: self.split,
        };
        let current = create_set(window, grid)?;
        let spare = match create_set(window, grid) {
            Ok(spare) => spare,
            Err(error) => {
                for texture in current {
                    window.drop_texture(texture);
                }
                return Err(error);
            }
        };
        let count = (tiles.x * tiles.y) as usize;
        self.rings = Some(Rings {
            grid,
            current: Ring::new(current, level, count),
            spare: Ring::new(spare, level, count),
        });
        self.window = Some(id);
        self.generation = generation;
        Ok(())
    }
}

impl Ring {
    fn new(textures: Vec<TextureId>, level: u32, count: usize) -> Self {
        Self {
            textures,
            level,
            slots: vec![None; count],
        }
    }

    fn reset(&mut self, level: u32) {
        self.level = level;
        self.slots.fill(None);
    }

    fn forget(&mut self, tiles: Point<i32>, point: ProjectionTilePoint) {
        let factor = 1 << self.level;
        let point = ProjectionTilePoint::new(point.x.div_euclid(factor), point.y.div_euclid(factor));
        let slot = slot_index(tiles, point);
        if self.slots[slot] == Some(point) {
            self.slots[slot] = None;
        }
    }
}

impl Grid {
    fn chunks(&self) -> Point<i32> {
        point(
            if self.tiles.x > self.split.x { 2 } else { 1 },
            if self.tiles.y > self.split.y { 2 } else { 1 },
        )
    }

    fn chunk_size(&self, column: i32, row: i32) -> Size<DevicePixels> {
        let axis = |tiles: i32, split: i32, index: i32| {
            let extent = if index == 0 { tiles.min(split) } else { tiles - split };
            DevicePixels(extent * TILE)
        };
        size(
            axis(self.tiles.x, self.split.x, column),
            axis(self.tiles.y, self.split.y, row),
        )
    }

    fn locate(&self, x: i32, y: i32) -> (usize, Point<DevicePixels>) {
        let x = x.rem_euclid(self.tiles.x);
        let y = y.rem_euclid(self.tiles.y);
        let column = (x >= self.split.x) as i32;
        let row = (y >= self.split.y) as i32;
        let index = (row * self.chunks().x + column) as usize;
        let origin = point(
            DevicePixels((x - column * self.split.x) * TILE),
            DevicePixels((y - row * self.split.y) * TILE),
        );
        (index, origin)
    }
}

fn create_set(window: &Window, grid: Grid) -> Result<Vec<TextureId>> {
    let chunks = grid.chunks();
    let mut textures = Vec::with_capacity((chunks.x * chunks.y) as usize);
    for row in 0..chunks.y {
        for column in 0..chunks.x {
            match window.create_texture(grid.chunk_size(column, row), TextureFormat::Bgra8Unorm) {
                Ok(texture) => textures.push(texture),
                Err(error) => {
                    for texture in textures {
                        window.drop_texture(texture);
                    }
                    return Err(error);
                }
            }
        }
    }
    Ok(textures)
}

fn shader_source(chunks: Point<i32>) -> String {
    let body = match (chunks.x, chunks.y) {
        (1, 1) => "    return textureLoad(t0, texel, 0);",
        (2, 1) => {
            "    let split = i32(params.split.x);
    if (texel.x < split) {
        return textureLoad(t0, texel, 0);
    }
    return textureLoad(t1, texel - vec2<i32>(split, 0), 0);"
        }
        (1, 2) => {
            "    let split = i32(params.split.y);
    if (texel.y < split) {
        return textureLoad(t0, texel, 0);
    }
    return textureLoad(t1, texel - vec2<i32>(0, split), 0);"
        }
        _ => {
            "    let split = vec2<i32>(params.split);
    if (texel.y < split.y) {
        if (texel.x < split.x) {
            return textureLoad(t0, texel, 0);
        }
        return textureLoad(t1, texel - vec2<i32>(split.x, 0), 0);
    }
    if (texel.x < split.x) {
        return textureLoad(t2, texel - vec2<i32>(0, split.y), 0);
    }
    return textureLoad(t3, texel - split, 0);"
        }
    };
    format!(
        "fn load(texel: vec2<i32>) -> vec4<f32> {{\n{body}\n}}\n\n{}",
        include_str!("view.wgsl")
    )
}

fn fill(
    window: &Window,
    buffer: &mut Vec<u8>,
    grid: Grid,
    ring: &mut Ring,
    document: &mut Document,
    range: &TileRange,
) -> Result<()> {
    let tiles = grid.tiles;
    let present = |ring: &Ring, x: i32, y: i32| {
        let point = ProjectionTilePoint::new(x, y);
        ring.slots[slot_index(tiles, point)] == Some(point)
    };
    for y in range.min.y..range.max.y {
        let mut x = range.min.x;
        while x < range.max.x {
            if present(ring, x, y) {
                x += 1;
                continue;
            }
            let start = x;
            x += 1;
            while x < range.max.x
                && x.rem_euclid(tiles.x) != 0
                && x.rem_euclid(tiles.x) != grid.split.x
                && !present(ring, x, y)
            {
                x += 1;
            }
            upload_run(window, buffer, grid, ring, document, start, x, y)?;
            for x in start..x {
                let point = ProjectionTilePoint::new(x, y);
                ring.slots[slot_index(tiles, point)] = Some(point);
            }
        }
    }
    Ok(())
}

fn upload_run(
    window: &Window,
    buffer: &mut Vec<u8>,
    grid: Grid,
    ring: &Ring,
    document: &mut Document,
    start: i32,
    end: i32,
    y: i32,
) -> Result<()> {
    let tile = TILE as usize;
    let width = (end - start) as usize * tile;
    let length = width * tile * 4;
    if buffer.len() < length {
        buffer.resize(length, 0);
    }
    let buffer = &mut buffer[..length];
    for (index, x) in (start..end).enumerate() {
        let pixels = document
            .reduced_tile(ring.level, ProjectionTilePoint::new(x, y))
            .map(|pixels| Bgra8::as_bytes(pixels));
        for row in 0..tile {
            let target = (row * width + index * tile) * 4;
            let bytes = &mut buffer[target..target + tile * 4];
            match pixels {
                Some(pixels) => bytes.copy_from_slice(&pixels[row * tile * 4..(row + 1) * tile * 4]),
                None => bytes.fill(0),
            }
        }
    }
    let (index, origin) = grid.locate(start, y);
    window.update_texture(
        ring.textures[index],
        Bounds::new(origin, size(DevicePixels(width as i32), DevicePixels(TILE))),
        buffer,
        width * 4,
    )
}

fn level_for(scale: f32) -> u32 {
    (-scale.log2()).floor().max(0.) as u32
}

fn texture_tiles(document: &Document, device: Point<f32>, split: Point<i32>) -> (Point<i32>, bool) {
    let axis = |extent: f32, document: u32, split: i32| {
        let wanted = ((extent * 2.).ceil() as u32).max(1).div_ceil(TEXTURE_STEP) * TEXTURE_STEP;
        let document = document.max(1).div_ceil(TILE as u32) * TILE as u32;
        let logical = wanted.min(document) / TILE as u32;
        let limit = 2 * split as u32;
        ((logical.min(limit)) as i32, logical > limit)
    };
    let document_size = document.size();
    let (x, clamped_x) = axis(device.x, document_size.width, split.x);
    let (y, clamped_y) = axis(device.y, document_size.height, split.y);
    (point(x, y), clamped_x || clamped_y)
}

fn fit_level(
    document: &Document,
    device: Point<f32>,
    pan: Point<f32>,
    scale: f32,
    mut level: u32,
    tiles: Point<i32>,
) -> u32 {
    while level < 20 {
        let span = visible_span(document, device, pan, scale, level);
        if span.max.x - span.min.x <= tiles.x && span.max.y - span.min.y <= tiles.y {
            break;
        }
        level += 1;
    }
    level
}

fn slot_index(tiles: Point<i32>, point: ProjectionTilePoint) -> usize {
    (point.y.rem_euclid(tiles.y) * tiles.x + point.x.rem_euclid(tiles.x)) as usize
}

fn visible_tiles(
    document: &Document,
    device: Point<f32>,
    pan: Point<f32>,
    scale: f32,
    level: u32,
    tiles: Point<i32>,
) -> TileRange {
    let span = visible_span(document, device, pan, scale, level);
    let tile = (TILE as u32 * (1 << level)) as f32 * scale;
    let axis = |min: i32, max: i32, pan: f32, extent: f32, limit: i32| {
        if max - min <= limit {
            return (min, max);
        }
        let centre = ((extent / 2. - pan) / tile).floor() as i32;
        let start = (centre - limit / 2).clamp(min, max - limit);
        (start, start + limit)
    };
    let (min_x, max_x) = axis(span.min.x, span.max.x, pan.x, device.x, tiles.x);
    let (min_y, max_y) = axis(span.min.y, span.max.y, pan.y, device.y, tiles.y);
    TileRange {
        min: point(min_x, min_y),
        max: point(max_x, max_y),
    }
}

fn visible_span(
    document: &Document,
    device: Point<f32>,
    pan: Point<f32>,
    scale: f32,
    level: u32,
) -> TileRange {
    let span = TILE as u32 * (1 << level);
    let tile = span as f32 * scale;
    let columns = document.size().width.div_ceil(span) as i32;
    let rows = document.size().height.div_ceil(span) as i32;
    let axis = |pan: f32, extent: f32, count: i32| {
        let min = ((-pan / tile).floor() as i32).clamp(0, count);
        let max = (((extent - pan) / tile).ceil() as i32).clamp(min, count);
        (min, max)
    };
    let (min_x, max_x) = axis(pan.x, device.x, columns);
    let (min_y, max_y) = axis(pan.y, device.y, rows);
    TileRange {
        min: point(min_x, min_y),
        max: point(max_x, max_y),
    }
}
