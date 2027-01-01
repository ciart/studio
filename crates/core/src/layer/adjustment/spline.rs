pub(super) struct NaturalSpline {
    xs: Vec<f64>,
    ys: Vec<f64>,
    second: Vec<f64>,
}

impl NaturalSpline {
    pub(super) fn new(points: &[(f64, f64)]) -> Option<Self> {
        let n = points.len();
        if n < 2 || points.windows(2).any(|pair| pair[1].0 <= pair[0].0) {
            return None;
        }
        let xs: Vec<f64> = points.iter().map(|point| point.0).collect();
        let ys: Vec<f64> = points.iter().map(|point| point.1).collect();
        let mut second = vec![0.; n];
        if n > 2 {
            let mut upper = vec![0.; n];
            let mut rhs = vec![0.; n];
            for i in 1..n - 1 {
                let h0 = xs[i] - xs[i - 1];
                let h1 = xs[i + 1] - xs[i];
                let diagonal = 2. * (h0 + h1);
                let value = 6. * ((ys[i + 1] - ys[i]) / h1 - (ys[i] - ys[i - 1]) / h0);
                let pivot = diagonal - h0 * upper[i - 1];
                upper[i] = h1 / pivot;
                rhs[i] = (value - h0 * rhs[i - 1]) / pivot;
            }
            for i in (1..n - 1).rev() {
                second[i] = rhs[i] - upper[i] * second[i + 1];
            }
        }
        Some(Self { xs, ys, second })
    }

    pub(super) fn first(&self) -> f64 {
        self.xs[0]
    }

    pub(super) fn last(&self) -> f64 {
        self.xs[self.xs.len() - 1]
    }

    pub(super) fn at(&self, x: f64) -> f64 {
        let x = x.clamp(self.first(), self.last());
        let segment = match self.xs.iter().position(|value| *value > x) {
            Some(0) => 0,
            Some(index) => index - 1,
            None => self.xs.len() - 2,
        };
        let (x0, x1) = (self.xs[segment], self.xs[segment + 1]);
        let (y0, y1) = (self.ys[segment], self.ys[segment + 1]);
        let (m0, m1) = (self.second[segment], self.second[segment + 1]);
        let h = x1 - x0;
        let a = (x1 - x) / h;
        let b = (x - x0) / h;
        a * y0 + b * y1 + ((a * a * a - a) * m0 + (b * b * b - b) * m1) * h * h / 6.
    }
}

pub(super) fn interpolate(x: f64, xs: &[f64], ys: &[f64]) -> f64 {
    if xs.is_empty() {
        return x;
    }
    if x <= xs[0] {
        return ys[0];
    }
    let last = xs.len() - 1;
    if x >= xs[last] {
        return ys[last];
    }
    let index = xs.partition_point(|value| *value <= x);
    let (x0, x1) = (xs[index - 1], xs[index]);
    let (y0, y1) = (ys[index - 1], ys[index]);
    if x1 <= x0 {
        return y1;
    }
    y0 + (y1 - y0) * (x - x0) / (x1 - x0)
}
