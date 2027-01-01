pub const MAX_POINTS: usize = 8;

const MIN_GAP: f32 = 0.01;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CurvePoint {
    pub x: f32,
    pub y: f32,
}

impl CurvePoint {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PressureCurve {
    points: [CurvePoint; MAX_POINTS],
    len: u8,
}

impl Default for PressureCurve {
    fn default() -> Self {
        Self::LINEAR
    }
}

const fn preset(middle: Option<CurvePoint>) -> PressureCurve {
    let mut points = [CurvePoint::new(1., 1.); MAX_POINTS];
    points[0] = CurvePoint::new(0., 0.);
    match middle {
        Some(point) => {
            points[1] = point;
            PressureCurve { points, len: 3 }
        }
        None => PressureCurve { points, len: 2 },
    }
}

fn unit(value: f32) -> f32 {
    if value >= 1. {
        1.
    } else if value > 0. {
        value
    } else {
        0.
    }
}

impl PressureCurve {
    pub const LINEAR: Self = preset(None);
    pub const SOFT: Self = preset(Some(CurvePoint::new(0.3, 0.6)));
    pub const HARD: Self = preset(Some(CurvePoint::new(0.6, 0.3)));

    pub fn from_points(points: &[CurvePoint]) -> Self {
        let mut sorted: Vec<CurvePoint> = points
            .iter()
            .map(|point| CurvePoint::new(unit(point.x), unit(point.y)))
            .collect();
        sorted.sort_by(|a, b| a.x.total_cmp(&b.x));
        let start = sorted.first().map_or(0., |point| point.y);
        let end = sorted.last().map_or(1., |point| point.y);
        let mut curve = Self::LINEAR;
        curve.points[0].y = start;
        curve.points[1].y = end;
        for point in sorted {
            if point.x > 0. && point.x < 1. {
                curve.insert(point);
            }
        }
        curve
    }

    pub fn points(&self) -> &[CurvePoint] {
        &self.points[..self.len as usize]
    }

    pub fn is_full(&self) -> bool {
        self.len as usize >= MAX_POINTS
    }

    pub fn is_end(&self, index: usize) -> bool {
        index == 0 || index + 1 == self.len as usize
    }

    pub fn start(&self) -> f32 {
        self.points[0].y
    }

    pub fn insert(&mut self, point: CurvePoint) -> Option<usize> {
        if self.is_full() {
            return None;
        }
        let x = unit(point.x);
        let len = self.len as usize;
        let index = self.points[..len].iter().position(|other| other.x > x)?;
        if index == 0
            || x - self.points[index - 1].x < MIN_GAP
            || self.points[index].x - x < MIN_GAP
        {
            return None;
        }
        self.points.copy_within(index..len, index + 1);
        self.points[index] = CurvePoint::new(x, unit(point.y));
        self.len += 1;
        Some(index)
    }

    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.len as usize || self.is_end(index) {
            return false;
        }
        let len = self.len as usize;
        self.points.copy_within(index + 1..len, index);
        self.len -= 1;
        self.points[self.len as usize] = CurvePoint::new(1., 1.);
        true
    }

    pub fn move_point(&mut self, index: usize, point: CurvePoint) {
        let len = self.len as usize;
        if index >= len {
            return;
        }
        let y = unit(point.y);
        let x = if index == 0 {
            0.
        } else if index + 1 == len {
            1.
        } else {
            let low = self.points[index - 1].x + MIN_GAP;
            let high = self.points[index + 1].x - MIN_GAP;
            unit(point.x).max(low).min(high)
        };
        self.points[index] = CurvePoint::new(x, y);
    }

    pub fn evaluate(&self, input: f32) -> f32 {
        let x = unit(input);
        let points = self.points();
        let last = points.len() - 1;
        let segment = points[1..]
            .iter()
            .position(|point| x <= point.x)
            .unwrap_or(last - 1);
        let (left, right) = (points[segment], points[segment + 1]);
        let width = right.x - left.x;
        if width <= 0. {
            return unit(right.y);
        }
        let secant = |index: usize| {
            let (a, b) = (points[index], points[index + 1]);
            (b.y - a.y) / (b.x - a.x)
        };
        let slope = secant(segment);
        let tangent = |index: usize| {
            if index == 0 {
                return secant(0);
            }
            if index == last {
                return secant(last - 1);
            }
            let (before, after) = (secant(index - 1), secant(index));
            if before * after <= 0. {
                return 0.;
            }
            let mean = (before + after) / 2.;
            let limit = 3. * before.abs().min(after.abs());
            if mean > 0. {
                mean.min(limit)
            } else {
                mean.max(-limit)
            }
        };
        let (mut start, mut end) = (tangent(segment), tangent(segment + 1));
        if slope == 0. {
            start = 0.;
            end = 0.;
        } else {
            let limit = 3. * slope;
            let clamp = |tangent: f32| {
                if limit > 0. {
                    tangent.max(0.).min(limit)
                } else {
                    tangent.min(0.).max(limit)
                }
            };
            start = clamp(start);
            end = clamp(end);
        }
        let t = (x - left.x) / width;
        let t2 = t * t;
        let t3 = t2 * t;
        let h00 = 2. * t3 - 3. * t2 + 1.;
        let h10 = t3 - 2. * t2 + t;
        let h01 = -2. * t3 + 3. * t2;
        let h11 = t3 - t2;
        unit(h00 * left.y + h10 * width * start + h01 * right.y + h11 * width * end)
    }
}
