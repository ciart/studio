use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unit {
    #[default]
    Pixel,
    Millimetre,
    Centimetre,
    Inch,
}

impl Unit {
    pub const ALL: [Self; 4] = [Self::Pixel, Self::Millimetre, Self::Centimetre, Self::Inch];

    pub fn label(self) -> &'static str {
        match self {
            Self::Pixel => "px",
            Self::Millimetre => "mm",
            Self::Centimetre => "cm",
            Self::Inch => "in",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|unit| unit.label() == label)
    }

    fn per_inch(self, ppi: f64) -> f64 {
        match self {
            Self::Pixel => ppi,
            Self::Millimetre => 25.4,
            Self::Centimetre => 2.54,
            Self::Inch => 1.,
        }
    }

    pub fn to_pixels(self, value: f64, ppi: f64) -> f64 {
        value / self.per_inch(ppi) * ppi
    }

    pub fn from_pixels(self, pixels: f64, ppi: f64) -> f64 {
        pixels / ppi * self.per_inch(ppi)
    }

    pub fn pixels(self, value: f64, ppi: f64) -> Option<u32> {
        let pixels = self.to_pixels(value, ppi).round();
        (pixels.is_finite() && pixels >= 1. && pixels <= u32::MAX as f64).then_some(pixels as u32)
    }

    pub fn format(self, value: f64) -> String {
        if self == Self::Pixel {
            return format!("{}", value.round());
        }
        format_number(value)
    }
}

pub fn format_number(value: f64) -> String {
    let text = format!("{:.2}", (value * 100.).round() / 100.);
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

const METRES_PER_INCH: f64 = 0.0254;

pub fn png_pixel_dims(ppi: f64) -> png::PixelDimensions {
    let per_metre = (ppi / METRES_PER_INCH).round().clamp(1., u32::MAX as f64) as u32;
    png::PixelDimensions {
        xppu: per_metre,
        yppu: per_metre,
        unit: png::Unit::Meter,
    }
}

pub fn png_ppi(path: &Path) -> Option<f64> {
    let file = std::fs::File::open(path).ok()?;
    let reader = png::Decoder::new(std::io::BufReader::new(file)).read_info().ok()?;
    let dimensions = reader.info().pixel_dims?;
    (dimensions.unit == png::Unit::Meter && dimensions.xppu > 0)
        .then(|| (dimensions.xppu as f64 * METRES_PER_INCH * 10.).round() / 10.)
        .filter(|ppi| *ppi > 0.)
}

pub fn parse_positive(text: &str) -> Option<f64> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a4_at_300_ppi() {
        assert_eq!(Unit::Millimetre.pixels(210., 300.), Some(2480));
        assert_eq!(Unit::Millimetre.pixels(297., 300.), Some(3508));
        assert_eq!(Unit::Inch.pixels(8.5, 300.), Some(2550));
        assert_eq!(Unit::Centimetre.pixels(2.54, 72.), Some(72));
        assert_eq!(Unit::Pixel.pixels(1920., 300.), Some(1920));
    }

    #[test]
    fn png_density() {
        for ppi in [72., 96., 144., 300., 350., 600.] {
            let dimensions = png_pixel_dims(ppi);
            assert_eq!((dimensions.xppu as f64 * METRES_PER_INCH * 10.).round() / 10., ppi);
        }
    }

    #[test]
    fn round_trip() {
        let mm = Unit::Millimetre.from_pixels(2480., 300.);
        assert_eq!(format_number(mm), "209.97");
        assert_eq!(Unit::Pixel.format(1920.), "1920");
        assert_eq!(format_number(8.5), "8.5");
        assert_eq!(format_number(21.), "21");
    }
}
