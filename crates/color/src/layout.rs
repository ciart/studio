use lcms2::PixelFormat;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Model {
    Gray,
    Rgb,
    Cmyk,
    Lab,
}

impl Model {
    pub fn channels(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::Rgb | Self::Lab => 3,
            Self::Cmyk => 4,
        }
    }

    fn pixel_type(self) -> u32 {
        match self {
            Self::Gray => 3,
            Self::Rgb => 4,
            Self::Cmyk => 6,
            Self::Lab => 10,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Depth {
    U8,
    U16,
    U16Be,
}

impl Depth {
    pub fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 | Self::U16Be => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Layout {
    pub model: Model,
    pub depth: Depth,
    pub alpha: bool,
    pub inverted: bool,
}

impl Layout {
    pub const fn new(model: Model, depth: Depth, alpha: bool) -> Self {
        Self {
            model,
            depth,
            alpha,
            inverted: false,
        }
    }

    pub const fn inverted(self) -> Self {
        Self {
            inverted: true,
            ..self
        }
    }

    pub fn bytes_per_pixel(self) -> usize {
        (self.model.channels() + self.alpha as usize) * self.depth.bytes()
    }

    pub(crate) fn format(self) -> PixelFormat {
        let swap = self.depth == Depth::U16Be && cfg!(target_endian = "little");
        PixelFormat(
            self.model.pixel_type() << 16
                | (swap as u32) << 11
                | (self.inverted as u32) << 13
                | (self.alpha as u32) << 7
                | (self.model.channels() as u32) << 3
                | self.depth.bytes() as u32,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Order {
    Rgba,
    Bgra,
    Rgba16,
    Bgra16,
}

impl Order {
    pub(crate) fn format(self) -> PixelFormat {
        match self {
            Self::Rgba => PixelFormat::RGBA_8,
            Self::Bgra => PixelFormat::BGRA_8,
            Self::Rgba16 => PixelFormat::RGBA_16,
            Self::Bgra16 => PixelFormat::BGRA_16,
        }
    }

    pub fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba | Self::Bgra => 4,
            Self::Rgba16 | Self::Bgra16 => 8,
        }
    }
}
