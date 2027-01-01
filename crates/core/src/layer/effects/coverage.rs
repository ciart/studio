pub const INFINITE: i32 = i32::MAX / 4;

const STRAIGHT: i32 = 256;
const DIAGONAL: i32 = 362;
const KNIGHT: i32 = 572;

const FORWARD: [(isize, isize, i32); 8] = [
    (0, -1, STRAIGHT),
    (-1, -1, DIAGONAL),
    (-1, 0, STRAIGHT),
    (-1, 1, DIAGONAL),
    (-1, -2, KNIGHT),
    (-1, 2, KNIGHT),
    (-2, -1, KNIGHT),
    (-2, 1, KNIGHT),
];

pub struct Plane<T> {
    pub x: i32,
    pub y: i32,
    pub width: usize,
    pub height: usize,
    pub values: Vec<T>,
}

impl<T: Copy + Default> Plane<T> {
    pub fn new(x: i32, y: i32, width: usize, height: usize) -> Self {
        Self {
            x,
            y,
            width,
            height,
            values: vec![T::default(); width * height],
        }
    }

    pub fn get(&self, x: i32, y: i32) -> T {
        let (column, row) = (x - self.x, y - self.y);
        if column < 0 || row < 0 || column as usize >= self.width || row as usize >= self.height {
            return T::default();
        }
        self.values[row as usize * self.width + column as usize]
    }
}

pub fn chamfer(field: &mut [i32], width: usize, height: usize) {
    let (w, h) = (width as isize, height as isize);
    for y in 0..h {
        for x in 0..w {
            let index = (y * w + x) as usize;
            let mut best = field[index];
            for (dy, dx, cost) in FORWARD {
                let (ny, nx) = (y + dy, x + dx);
                if ny < 0 || nx < 0 || nx >= w {
                    continue;
                }
                let value = field[(ny * w + nx) as usize];
                if value < INFINITE {
                    best = best.min(value + cost);
                }
            }
            field[index] = best;
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let index = (y * w + x) as usize;
            let mut best = field[index];
            for (dy, dx, cost) in FORWARD {
                let (ny, nx) = (y - dy, x - dx);
                if ny >= h || nx < 0 || nx >= w {
                    continue;
                }
                let value = field[(ny * w + nx) as usize];
                if value < INFINITE {
                    best = best.min(value + cost);
                }
            }
            field[index] = best;
        }
    }
}

fn near(alpha: u8) -> i32 {
    let value = (255 - 2 * alpha as i32) * 128;
    if value >= 0 {
        (value + 127) / 255
    } else {
        -((-value + 127) / 255)
    }
}

pub fn signed_distance(alpha: &Plane<u8>) -> Vec<i32> {
    let count = alpha.values.len();
    let mut outward = vec![INFINITE; count];
    let mut inward = vec![INFINITE; count];
    let (mut any_clear, mut any_solid) = (false, false);
    for (index, value) in alpha.values.iter().enumerate() {
        if *value > 0 {
            outward[index] = near(*value);
        } else {
            any_clear = true;
        }
        if *value < 255 {
            inward[index] = -near(*value);
        } else {
            any_solid = true;
        }
    }
    if any_clear {
        chamfer(&mut outward, alpha.width, alpha.height);
    }
    if any_solid {
        chamfer(&mut inward, alpha.width, alpha.height);
    }
    alpha
        .values
        .iter()
        .enumerate()
        .map(|(index, value)| match *value {
            0 => outward[index],
            255 => {
                if inward[index] >= INFINITE {
                    -INFINITE
                } else {
                    -inward[index]
                }
            }
            value => near(value),
        })
        .collect()
}

pub fn band(distance: i32, low: i32, high: i32) -> u32 {
    let a = (high as i64 - distance as i64 + 128).clamp(0, 256) as u32;
    let b = (distance as i64 - low as i64 + 128).clamp(0, 256) as u32;
    a * b
}

pub fn box_radii(fixed: i32) -> [i32; 3] {
    let sigma = fixed.max(0) as f64 / 256. * 0.45;
    if sigma < 0.25 {
        return [0; 3];
    }
    let variance = 12. * sigma * sigma;
    let ideal = (variance / 3. + 1.).sqrt();
    let mut lower = ideal.floor() as i64;
    if lower % 2 == 0 {
        lower -= 1;
    }
    let upper = lower + 2;
    let lower_f = lower as f64;
    let count = ((variance - 3. * lower_f * lower_f - 12. * lower_f - 9.) / (-4. * lower_f - 4.)).round() as i64;
    let mut radii = [0; 3];
    for (index, radius) in radii.iter_mut().enumerate() {
        let width = if (index as i64) < count { lower } else { upper };
        *radius = ((width - 1) / 2).max(0) as i32;
    }
    radii
}

fn box_pass(values: &mut [u16], scratch: &mut Vec<u16>, count: usize, stride: usize, lines: usize, step: usize, radius: usize) {
    if radius == 0 {
        return;
    }
    let width = (2 * radius + 1) as u32;
    let half = width / 2;
    scratch.resize(count, 0);
    for line in 0..lines {
        let base = line * step;
        let at = |index: usize| base + index * stride;
        let mut sum: u32 = 0;
        for index in 0..radius.min(count) {
            sum += values[at(index)] as u32;
        }
        for index in 0..count {
            let entering = index + radius;
            if entering < count {
                sum += values[at(entering)] as u32;
            }
            scratch[index] = ((sum + half) / width) as u16;
            if index >= radius {
                sum -= values[at(index - radius)] as u32;
            }
        }
        for index in 0..count {
            values[at(index)] = scratch[index];
        }
    }
}

pub fn blur(plane: &mut Plane<u16>, radii: [i32; 3]) {
    let mut scratch = Vec::new();
    let (width, height) = (plane.width, plane.height);
    for radius in radii {
        box_pass(&mut plane.values, &mut scratch, width, 1, height, width, radius.max(0) as usize);
    }
    for radius in radii {
        box_pass(&mut plane.values, &mut scratch, height, width, width, 1, radius.max(0) as usize);
    }
}

pub fn widen(alpha: &Plane<u8>, grow: i32) -> Plane<u16> {
    let mut output = Plane::new(alpha.x, alpha.y, alpha.width, alpha.height);
    if grow <= 0 {
        for (target, value) in output.values.iter_mut().zip(&alpha.values) {
            *target = *value as u16 * 257;
        }
        return output;
    }
    let stretched: Vec<u8> = alpha
        .values
        .iter()
        .map(|value| (*value as u32 * 128).min(255) as u8)
        .collect();
    let mut field: Vec<i32> = stretched
        .iter()
        .map(|value| if *value == 255 { 0 } else { INFINITE })
        .collect();
    if field.iter().any(|value| *value == 0) {
        chamfer(&mut field, alpha.width, alpha.height);
    }
    for ((target, value), distance) in output.values.iter_mut().zip(&stretched).zip(&field) {
        let reach = (grow as i64 + 256 - *distance as i64).clamp(0, 256) as u32;
        let reach = (reach * 65535 + 128) / 256;
        *target = (*value as u32 * 257).max(reach) as u16;
    }
    output
}

pub fn sample(source: &Plane<u16>, x: i32, y: i32, shift: (i32, i32)) -> u32 {
    let qx = (x << 8) - shift.0;
    let qy = (y << 8) - shift.1;
    let (ix, iy) = (qx >> 8, qy >> 8);
    let (fx, fy) = ((qx & 255) as u64, (qy & 255) as u64);
    if fx == 0 && fy == 0 {
        return source.get(ix, iy) as u32;
    }
    let taps = [
        (source.get(ix, iy) as u64, (256 - fx) * (256 - fy)),
        (source.get(ix + 1, iy) as u64, fx * (256 - fy)),
        (source.get(ix, iy + 1) as u64, (256 - fx) * fy),
        (source.get(ix + 1, iy + 1) as u64, fx * fy),
    ];
    let sum: u64 = taps.iter().map(|(value, weight)| value * weight).sum();
    ((sum + 32768) >> 16) as u32
}

pub fn to_byte(value: u32) -> u8 {
    ((value.min(65535) + 128) / 257) as u8
}

pub fn gain(value: u32, range: u8) -> u32 {
    let range = range.clamp(1, 100) as u32;
    (value * 100 / range).min(65535)
}
