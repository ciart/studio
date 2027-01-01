use studio_psd::vector::{Knot, Path, Point, Subpath};

const SAMPLES: usize = 16;
const TOLERANCE: f64 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Bounds {
    pub fn width(&self) -> usize {
        (self.right - self.left).max(0) as usize
    }

    pub fn height(&self) -> usize {
        (self.bottom - self.top).max(0) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    pub fn intersect(self, other: Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Edge {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

struct Component {
    operation: i16,
    edges: Vec<Edge>,
}

pub struct Coverage {
    base: f32,
    components: Vec<Component>,
    bounds: Bounds,
}

impl Coverage {
    pub fn new(path: &Path, width: u32, height: u32) -> Self {
        let base =
            if path.initial_fill_rule.is_some_and(|rule| rule != 0) && path.subpaths.is_empty() {
                1.
            } else {
                0.
            };
        let mut components: Vec<Component> = Vec::new();
        for subpath in &path.subpaths {
            let edges = edges(subpath, width as f64, height as f64);
            match components.last_mut() {
                Some(component) if subpath.operation == -1 => component.edges.extend(edges),
                _ => components.push(Component {
                    operation: subpath.operation,
                    edges,
                }),
            }
        }
        let mut bounds = Bounds {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        for edge in components.iter().flat_map(|component| &component.edges) {
            bounds = bounds.union(Bounds {
                left: edge.x0.min(edge.x1).floor() as i32,
                top: edge.y0.min(edge.y1).floor() as i32,
                right: edge.x0.max(edge.x1).ceil() as i32 + 1,
                bottom: edge.y0.max(edge.y1).ceil() as i32 + 1,
            });
        }
        Self {
            base,
            components,
            bounds,
        }
    }

    pub fn bounds(&self) -> Bounds {
        self.bounds
    }

    pub fn extent(&self) -> Option<Bounds> {
        let mut extent: Option<(f64, f64, f64, f64)> = None;
        for edge in self
            .components
            .iter()
            .flat_map(|component| &component.edges)
        {
            for (x, y) in [(edge.x0, edge.y0), (edge.x1, edge.y1)] {
                extent = Some(match extent {
                    None => (x, y, x, y),
                    Some((left, top, right, bottom)) => {
                        (left.min(x), top.min(y), right.max(x), bottom.max(y))
                    }
                });
            }
        }
        let (left, top, right, bottom) = extent?;
        let snap = |value: f64| {
            let pixel = value.round();
            if (value - pixel).abs() < 1e-3 {
                pixel
            } else {
                value
            }
        };
        Some(Bounds {
            left: snap(left).floor() as i32,
            top: snap(top).floor() as i32,
            right: snap(right).ceil() as i32,
            bottom: snap(bottom).ceil() as i32,
        })
    }

    pub fn outside(&self) -> f32 {
        self.combine(|_| 0.)
    }

    pub fn band(&self, bounds: Bounds) -> Vec<f32> {
        let planes: Vec<Vec<f32>> = self
            .components
            .iter()
            .map(|component| fill(&component.edges, bounds))
            .collect();
        (0..bounds.width() * bounds.height())
            .map(|index| self.combine(|component| planes[component][index]))
            .collect()
    }

    fn combine(&self, plane: impl Fn(usize) -> f32) -> f32 {
        let mut mask = self.base;
        for (index, component) in self.components.iter().enumerate() {
            let plane = plane(index);
            let first = index == 0;
            mask = match component.operation {
                0 => mask + plane - 2. * mask * plane,
                2 => {
                    if first {
                        mask = 1. - mask;
                    }
                    (mask - plane).max(0.)
                }
                3 => {
                    if first {
                        mask = 1. - mask;
                    }
                    mask * plane
                }
                _ => mask + plane - mask * plane,
            };
        }
        mask.clamp(0., 1.)
    }
}

fn edges(subpath: &Subpath, width: f64, height: f64) -> Vec<Edge> {
    let knots = &subpath.knots;
    if knots.len() <= 1 {
        return Vec::new();
    }
    let scale = |point: Point| (point.x * width, point.y * height);
    let mut points = vec![scale(knots[0].anchor)];
    let pairs: Vec<(&Knot, &Knot)> = if subpath.is_closed {
        knots.iter().zip(knots.iter().cycle().skip(1)).collect()
    } else {
        knots.iter().zip(knots.iter().skip(1)).collect()
    };
    for (a, b) in pairs {
        flatten(
            scale(a.anchor),
            scale(a.leaving),
            scale(b.preceding),
            scale(b.anchor),
            &mut points,
        );
    }
    let first = points[0];
    points.push(first);
    points
        .windows(2)
        .filter(|pair| pair[0].1 != pair[1].1)
        .map(|pair| Edge {
            x0: pair[0].0,
            y0: pair[0].1,
            x1: pair[1].0,
            y1: pair[1].1,
        })
        .collect()
}

fn flatten(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    points: &mut Vec<(f64, f64)>,
) {
    let second = |a: (f64, f64), b: (f64, f64), c: (f64, f64)| {
        ((a.0 - 2. * b.0 + c.0).powi(2) + (a.1 - 2. * b.1 + c.1).powi(2)).sqrt()
    };
    let curvature = second(p0, p1, p2).max(second(p1, p2, p3));
    let count = ((0.75 * curvature / TOLERANCE).sqrt().ceil() as usize).clamp(1, 1024);
    for step in 1..=count {
        let t = step as f64 / count as f64;
        let u = 1. - t;
        let (a, b, c, d) = (u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t);
        points.push((
            a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
            a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
        ));
    }
}

fn fill(edges: &[Edge], bounds: Bounds) -> Vec<f32> {
    let (width, height) = (bounds.width(), bounds.height());
    let mut plane = vec![0f32; width * height];
    let (top, bottom) = (bounds.top as f64, bounds.bottom as f64);
    let active: Vec<Edge> = edges
        .iter()
        .filter(|edge| {
            edge.y0.max(edge.y1) >= top
                && edge.y0.min(edge.y1) <= bottom
                && edge.x0.min(edge.x1) <= bounds.right as f64
        })
        .copied()
        .collect();
    if active.is_empty() {
        return plane;
    }
    let weight = 1. / SAMPLES as f32;
    let mut crossings = Vec::new();
    let mut row = vec![0f32; width + 1];
    for y in 0..height {
        row.fill(0.);
        for sample in 0..SAMPLES {
            let sy = top + y as f64 + (sample as f64 + 0.5) / SAMPLES as f64;
            crossings.clear();
            for edge in &active {
                let (low, high) = if edge.y0 < edge.y1 {
                    (edge.y0, edge.y1)
                } else {
                    (edge.y1, edge.y0)
                };
                if sy >= low && sy < high {
                    let x = edge.x0 + (sy - edge.y0) * (edge.x1 - edge.x0) / (edge.y1 - edge.y0);
                    crossings.push(x - bounds.left as f64);
                }
            }
            crossings.sort_by(f64::total_cmp);
            if crossings.len() % 2 == 1 {
                crossings.push(f64::INFINITY);
            }
            for span in crossings.chunks_exact(2) {
                add_span(&mut row, span[0], span[1], weight, width);
            }
        }
        let mut carry = 0f32;
        let line = &mut plane[y * width..(y + 1) * width];
        for (x, value) in line.iter_mut().enumerate() {
            carry += row[x];
            *value = carry.clamp(0., 1.);
        }
    }
    plane
}

fn add_span(row: &mut [f32], start: f64, end: f64, weight: f32, width: usize) {
    let start = start.clamp(0., width as f64);
    let end = end.clamp(0., width as f64);
    if end <= start {
        return;
    }
    let (first, last) = (start.floor() as usize, end.floor() as usize);
    if first == last {
        let cover = (end - start) as f32 * weight;
        row[first] += cover;
        row[first + 1] -= cover;
        return;
    }
    let head = (first as f64 + 1. - start) as f32 * weight;
    row[first] += head;
    row[first + 1] += weight - head;
    row[last] -= weight;
    let tail = (end - last as f64) as f32 * weight;
    row[last] += tail;
    if last + 1 <= width {
        row[last + 1] -= tail;
    }
}
