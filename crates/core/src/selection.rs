#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SelectionShape {
    pub points: Vec<(f64, f64)>,
    pub subtract: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Selection {
    pub shapes: Vec<SelectionShape>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PixelRect {
    pub fn from_corners(x0: i32, y0: i32, x1: i32, y1: i32) -> Option<Self> {
        (x1 > x0 && y1 > y0).then_some(Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    pub fn right(&self) -> i32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.height
    }

    pub fn area(&self) -> usize {
        self.width as usize * self.height as usize
    }

    pub fn intersect(&self, other: &Self) -> Option<Self> {
        Self::from_corners(
            self.x.max(other.x),
            self.y.max(other.y),
            self.right().min(other.right()),
            self.bottom().min(other.bottom()),
        )
    }

    pub fn union(&self, other: &Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self {
            x,
            y,
            width: self.right().max(other.right()) - x,
            height: self.bottom().max(other.bottom()) - y,
        }
    }
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        !self
            .shapes
            .iter()
            .any(|shape| !shape.subtract && shape.points.len() >= 3)
    }

    pub fn bounds(&self) -> Option<PixelRect> {
        let mut bounds: Option<PixelRect> = None;
        for shape in self.shapes.iter().filter(|shape| !shape.subtract) {
            let Some(rect) = shape_bounds(&shape.points) else {
                continue;
            };
            bounds = Some(match bounds {
                Some(bounds) => bounds.union(&rect),
                None => rect,
            });
        }
        bounds
    }

    pub fn mask(&self, rect: PixelRect) -> Vec<bool> {
        let width = rect.width as usize;
        let mut mask = vec![false; rect.area()];
        let mut spans = Vec::new();
        for (row, line) in mask.chunks_mut(width.max(1)).enumerate() {
            self.row_spans(rect.y + row as i32, &mut spans);
            for &(start, end, value) in &spans {
                let start = (start - rect.x as i64).clamp(0, width as i64);
                let end = (end - rect.x as i64).clamp(0, width as i64);
                line[start as usize..end as usize].fill(value);
            }
        }
        mask
    }

    pub(crate) fn row_spans(&self, y: i32, spans: &mut Vec<(i64, i64, bool)>) {
        spans.clear();
        let centre = y as f64 + 0.5;
        let mut crossings = Vec::new();
        for shape in &self.shapes {
            crossings.clear();
            let points = &shape.points;
            if points.len() < 3 {
                continue;
            }
            for (index, &(x1, y1)) in points.iter().enumerate() {
                let (x2, y2) = points[(index + 1) % points.len()];
                if (y1 <= centre) != (y2 <= centre) {
                    crossings.push(x1 + (centre - y1) * (x2 - x1) / (y2 - y1));
                }
            }
            crossings.sort_by(f64::total_cmp);
            for span in crossings.chunks_exact(2) {
                spans.push((
                    (span[0] - 0.5).ceil() as i64,
                    (span[1] - 0.5).ceil() as i64,
                    !shape.subtract,
                ));
            }
        }
    }

    pub(crate) fn row_intervals(&self, y: i32) -> Vec<(i64, i64)> {
        let mut spans = Vec::new();
        self.row_spans(y, &mut spans);
        let mut intervals: Vec<(i64, i64)> = Vec::new();
        for (start, end, value) in spans {
            if start >= end {
                continue;
            }
            let mut next = Vec::with_capacity(intervals.len() + 2);
            let mut merged = (start, end);
            for &(low, high) in &intervals {
                if high < start || low > end || (!value && (high == start || low == end)) {
                    next.push((low, high));
                } else if value {
                    merged = (merged.0.min(low), merged.1.max(high));
                } else {
                    if low < start {
                        next.push((low, start));
                    }
                    if high > end {
                        next.push((end, high));
                    }
                }
            }
            if value {
                next.push(merged);
            }
            next.sort_unstable();
            intervals = next;
        }
        intervals
    }
}

fn shape_bounds(points: &[(f64, f64)]) -> Option<PixelRect> {
    if points.len() < 3 {
        return None;
    }
    let mut min = (f64::INFINITY, f64::INFINITY);
    let mut max = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &(x, y) in points {
        min = (min.0.min(x), min.1.min(y));
        max = (max.0.max(x), max.1.max(y));
    }
    PixelRect::from_corners(
        min.0.floor() as i32,
        min.1.floor() as i32,
        max.0.ceil() as i32,
        max.1.ceil() as i32,
    )
}
