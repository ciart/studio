use crate::{
    selection::{Selection, SelectionShape},
    space::DocumentPoint,
};

pub const MIN_SYMMETRY_LINES: u8 = 2;

pub const MAX_SYMMETRY_LINES: u8 = 32;

pub type Affine = [f64; 6];

pub const IDENTITY: Affine = [1., 0., 0., 1., 0., 0.];

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Symmetry {
    pub center: DocumentPoint,
    pub angle: f64,
    pub count: u8,
    pub mirror: bool,
}

impl Default for Symmetry {
    fn default() -> Self {
        Self {
            center: DocumentPoint::origin(),
            angle: 90.,
            count: 2,
            mirror: true,
        }
    }
}

impl Symmetry {
    pub fn is_valid(&self) -> bool {
        self.center.x.is_finite()
            && self.center.y.is_finite()
            && self.angle.is_finite()
            && (MIN_SYMMETRY_LINES..=MAX_SYMMETRY_LINES).contains(&self.count)
            && (!self.mirror || self.count % 2 == 0)
    }

    pub fn normalized(mut self) -> Self {
        self.count = self.count.clamp(MIN_SYMMETRY_LINES, MAX_SYMMETRY_LINES);
        if self.mirror && self.count % 2 == 1 {
            self.count += 1;
        }
        self.angle = self.angle.rem_euclid(360.);
        self
    }

    fn rotations(&self) -> u32 {
        if self.mirror { self.count as u32 / 2 } else { self.count as u32 }
    }

    pub fn sector(&self) -> f64 {
        if self.mirror {
            180. / self.rotations() as f64
        } else {
            360. / self.rotations() as f64
        }
    }

    pub fn line_angles(&self) -> Vec<f64> {
        let step = self.sector();
        (0..self.count as u32)
            .map(|index| self.angle + step * index as f64)
            .collect()
    }

    pub fn transforms(&self) -> Vec<Affine> {
        if !self.is_valid() {
            return vec![IDENTITY];
        }
        let rotations = self.rotations();
        let step = 360. / rotations as f64;
        let mut transforms: Vec<Affine> = (0..rotations)
            .map(|index| {
                let (sin, cos) = sin_cos_degrees(step * index as f64);
                about(self.center, [cos, sin, -sin, cos])
            })
            .collect();
        if self.mirror {
            let half = 180. / rotations as f64;
            transforms.extend((0..rotations).map(|index| {
                let (sin, cos) = sin_cos_degrees(2. * (self.angle + half * index as f64));
                about(self.center, [cos, sin, sin, -cos])
            }));
        }
        transforms
    }

    pub fn sector_polygon(&self, radius: f64) -> Vec<(f64, f64)> {
        let sector = self.sector();
        let steps = (sector / 45.).ceil().max(1.) as u32;
        let reach = radius / libm::cos((sector / steps as f64 / 2.).to_radians());
        let mut points = vec![(self.center.x, self.center.y)];
        for index in 0..=steps {
            let (sin, cos) = sin_cos_degrees(self.angle + sector * index as f64 / steps as f64);
            points.push((self.center.x + cos * reach, self.center.y + sin * reach));
        }
        points
    }

    pub fn primary(&self, selection: &Selection, radius: f64) -> Selection {
        let sector = self.sector_polygon(radius);
        Selection {
            shapes: selection
                .shapes
                .iter()
                .filter_map(|shape| {
                    let points = clip_convex(&shape.points, &sector);
                    (points.len() >= 3).then_some(SelectionShape {
                        points,
                        subtract: shape.subtract,
                    })
                })
                .collect(),
        }
    }

    pub fn mirror_selection(&self, selection: &Selection) -> Selection {
        let transforms = self.transforms();
        Selection {
            shapes: transforms
                .iter()
                .flat_map(|transform| {
                    selection.shapes.iter().map(move |shape| map_shape(*transform, shape))
                })
                .collect(),
        }
    }
}

pub fn map(matrix: Affine, x: f64, y: f64) -> (f64, f64) {
    (
        matrix[0] * x + matrix[2] * y + matrix[4],
        matrix[1] * x + matrix[3] * y + matrix[5],
    )
}

pub fn map_shape(matrix: Affine, shape: &SelectionShape) -> SelectionShape {
    SelectionShape {
        points: shape.points.iter().map(|&(x, y)| map(matrix, x, y)).collect(),
        subtract: shape.subtract,
    }
}

pub fn multiply(a: Affine, b: Affine) -> Affine {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

pub fn invert(m: Affine) -> Option<Affine> {
    let determinant = m[0] * m[3] - m[1] * m[2];
    if determinant.abs() < 1e-12 {
        return None;
    }
    let a = m[3] / determinant;
    let b = -m[1] / determinant;
    let c = -m[2] / determinant;
    let d = m[0] / determinant;
    Some([a, b, c, d, -(a * m[4] + c * m[5]), -(b * m[4] + d * m[5])])
}

pub fn sin_cos_degrees(degrees: f64) -> (f64, f64) {
    let degrees = degrees.rem_euclid(360.);
    match degrees {
        0. => (0., 1.),
        90. => (1., 0.),
        180. => (0., -1.),
        270. => (-1., 0.),
        _ => {
            let radians = degrees.to_radians();
            (libm::sin(radians), libm::cos(radians))
        }
    }
}

fn about(center: DocumentPoint, linear: [f64; 4]) -> Affine {
    let [a, b, c, d] = linear;
    [
        a,
        b,
        c,
        d,
        center.x - (a * center.x + c * center.y),
        center.y - (b * center.x + d * center.y),
    ]
}

fn clip_convex(subject: &[(f64, f64)], clip: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let orientation = area(clip).signum();
    let mut output = subject.to_vec();
    for index in 0..clip.len() {
        if output.is_empty() {
            break;
        }
        let a = clip[index];
        let b = clip[(index + 1) % clip.len()];
        let side = |p: (f64, f64)| orientation * ((b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0));
        let input = std::mem::take(&mut output);
        for (position, &current) in input.iter().enumerate() {
            let previous = input[(position + input.len() - 1) % input.len()];
            let (now, before) = (side(current), side(previous));
            if now >= 0. {
                if before < 0. {
                    output.push(crossing(previous, current, before, now));
                }
                output.push(current);
            } else if before >= 0. {
                output.push(crossing(previous, current, before, now));
            }
        }
    }
    output
}

fn crossing(from: (f64, f64), to: (f64, f64), a: f64, b: f64) -> (f64, f64) {
    let t = a / (a - b);
    (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)
}

fn area(points: &[(f64, f64)]) -> f64 {
    (0..points.len())
        .map(|index| {
            let (x0, y0) = points[index];
            let (x1, y1) = points[(index + 1) % points.len()];
            x0 * y1 - x1 * y0
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9
    }

    #[test]
    fn vertical_mirror_flips_x() {
        let symmetry = Symmetry {
            center: DocumentPoint::new(100., 50.),
            angle: 90.,
            count: 2,
            mirror: true,
        };
        let transforms = symmetry.transforms();
        assert_eq!(transforms.len(), 2);
        assert_eq!(map(transforms[0], 30., 20.), (30., 20.));
        assert_eq!(map(transforms[1], 30., 20.), (170., 20.));
    }

    #[test]
    fn rotation_makes_count_copies() {
        let symmetry = Symmetry {
            center: DocumentPoint::new(0., 0.),
            angle: 0.,
            count: 4,
            mirror: false,
        };
        let points: Vec<_> = symmetry.transforms().iter().map(|t| map(*t, 10., 0.)).collect();
        assert_eq!(points, vec![(10., 0.), (0., 10.), (-10., 0.), (0., -10.)]);
    }

    #[test]
    fn mirror_with_six_lines_makes_six_copies() {
        let symmetry = Symmetry {
            center: DocumentPoint::new(5., 5.),
            angle: 30.,
            count: 6,
            mirror: true,
        };
        let transforms = symmetry.transforms();
        assert_eq!(transforms.len(), 6);
        for transform in &transforms {
            assert!(close(map(*transform, 5., 5.), (5., 5.)));
        }
    }

    #[test]
    fn primary_clips_to_sector() {
        let symmetry = Symmetry {
            center: DocumentPoint::new(50., 50.),
            angle: 90.,
            count: 2,
            mirror: true,
        };
        let selection = Selection {
            shapes: vec![SelectionShape {
                points: vec![(0., 0.), (100., 0.), (100., 100.), (0., 100.)],
                subtract: false,
            }],
        };
        let primary = symmetry.primary(&selection, 1000.);
        assert_eq!(primary.shapes.len(), 1);
        let xs: Vec<f64> = primary.shapes[0].points.iter().map(|p| p.0).collect();
        assert!(xs.iter().all(|x| *x <= 50. + 1e-9));
        assert!(xs.iter().any(|x| (*x - 0.).abs() < 1e-9));
    }

    #[test]
    fn symmetric_stroke_paints_mirrored_tile() {
        use crate::{
            brush::BrushSettings,
            layer::LayerId,
            operation::StrokeSample,
            pixel::Bgra8,
            space::{DocumentVector, TileGridPoint},
            stroke::{StrokeBuffer, StrokeColor},
        };
        let symmetry = Symmetry {
            center: DocumentPoint::new(256., 0.),
            angle: 90.,
            count: 2,
            mirror: true,
        };
        let mut buffer = StrokeBuffer::new(
            LayerId(1),
            0,
            DocumentVector::zero(),
            StrokeColor::Paint(Bgra8 { b: 0, g: 0, r: 0, a: 255 }),
            255,
            BrushSettings::default(),
            None,
        )
        .with_symmetry(Some(symmetry));
        buffer.add_samples(&[StrokeSample {
            position: DocumentPoint::new(10., 10.),
            pressure: 1.,
        }]);
        assert!(buffer.tile(TileGridPoint::new(0, 0)).is_some());
        assert!(buffer.tile(TileGridPoint::new(7, 0)).is_some());
    }

    #[test]
    fn strokes_without_symmetry_keep_the_old_layout() {
        use crate::{
            brush::BrushSettings,
            layer::LayerId,
            operation::{Operation, OperationKind, StrokeOperation, decode, encode},
            selection::Selection,
            stroke::StrokeColor,
        };
        #[derive(serde::Serialize)]
        enum OldKind {
            Stroke(OldStroke),
        }
        #[derive(serde::Serialize)]
        enum OldStroke {
            Begin {
                layer: LayerId,
                frame: u32,
                brush: BrushSettings,
                color: StrokeColor,
                opacity: u8,
                selection: Option<Selection>,
                mask: bool,
            },
        }
        let begin = |symmetry| Operation {
            author: Default::default(),
            action: Default::default(),
            kind: OperationKind::Stroke(StrokeOperation::Begin {
                layer: LayerId(3),
                frame: 0,
                brush: BrushSettings::default(),
                color: StrokeColor::Erase,
                opacity: 200,
                selection: None,
                mask: false,
                symmetry,
            }),
        };
        let plain = encode(&[begin(None)]);
        let mut old = vec![0xfe, 0x01];
        rmp_serde::encode::write(
            &mut old,
            &[(
                crate::operation::Participant::default(),
                crate::operation::ActionId::default(),
                OldKind::Stroke(OldStroke::Begin {
                    layer: LayerId(3),
                    frame: 0,
                    brush: BrushSettings::default(),
                    color: StrokeColor::Erase,
                    opacity: 200,
                    selection: None,
                    mask: false,
                }),
            )],
        )
        .unwrap();
        assert_eq!(plain, old);
        let ruler = Symmetry {
            center: DocumentPoint::new(4., 5.),
            angle: 30.,
            count: 6,
            mirror: false,
        };
        let decoded = decode(&encode(&[begin(Some(ruler))])).unwrap();
        assert!(decoded == vec![begin(Some(ruler))]);
    }
}
