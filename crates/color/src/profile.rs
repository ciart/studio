use std::sync::Arc;

use lcms2::{
    CIExyY, CIExyYTRIPLE, ColorSpaceSignature, Flags, Intent, Locale, MLU, PixelFormat,
    ProfileClassSignature, Tag, TagSignature, ThreadContext, ToneCurve, Transform,
};
use studio_core::color_space::ColorSpace;

use crate::{
    error::Error,
    layout::{Depth, Layout, Model},
};

const MAX_BYTES: usize = 32 << 20;
const MAX_TAGS: usize = 1024;
const HEADER: usize = 128;

type LcmsProfile = lcms2::Profile<ThreadContext>;

#[derive(Clone, Debug, PartialEq)]
enum Source {
    Icc(Arc<[u8]>),
    Lab,
    Document(ColorSpace),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    source: Source,
    model: Model,
    wide: bool,
}

impl Profile {
    pub fn from_icc(bytes: &[u8]) -> Result<Self, Error> {
        let bytes: Arc<[u8]> = bytes[..check_header(bytes)?].into();
        let context = ThreadContext::new();
        let profile =
            LcmsProfile::new_icc_context(&context, &bytes).map_err(|_| Error::Malformed)?;
        match profile.device_class() {
            ProfileClassSignature::InputClass
            | ProfileClassSignature::DisplayClass
            | ProfileClassSignature::OutputClass
            | ProfileClassSignature::ColorSpaceClass => {}
            _ => return Err(Error::UnsupportedClass),
        }
        let model = match profile.color_space() {
            ColorSpaceSignature::GrayData => Model::Gray,
            ColorSpaceSignature::RgbData => Model::Rgb,
            ColorSpaceSignature::CmykData => Model::Cmyk,
            ColorSpaceSignature::LabData => Model::Lab,
            _ => return Err(Error::UnsupportedModel),
        };
        if !matches!(
            profile.pcs(),
            ColorSpaceSignature::XYZData | ColorSpaceSignature::LabData
        ) {
            return Err(Error::Malformed);
        }
        let wide = beyond_srgb(&context, &profile, model)?;
        drop(profile);
        Ok(Self {
            source: Source::Icc(bytes),
            model,
            wide,
        })
    }

    pub fn lab() -> Self {
        Self {
            source: Source::Lab,
            model: Model::Lab,
            wide: true,
        }
    }

    pub fn document(color_space: ColorSpace) -> Self {
        Self {
            source: Source::Document(color_space),
            model: Model::Rgb,
            wide: !color_space.is_srgb(),
        }
    }

    pub fn model(&self) -> Model {
        self.model
    }

    pub fn suggested_space(&self) -> ColorSpace {
        if self.wide {
            ColorSpace::DisplayP3
        } else {
            ColorSpace::Srgb
        }
    }

    pub fn equivalent_space(&self) -> Option<ColorSpace> {
        match &self.source {
            Source::Document(color_space) => Some(*color_space),
            Source::Lab => None,
            Source::Icc(_) if self.model != Model::Rgb => None,
            Source::Icc(_) => ColorSpace::ALL
                .into_iter()
                .find(|color_space| self.matches(*color_space).unwrap_or(false)),
        }
    }

    pub fn icc(&self) -> Result<Vec<u8>, Error> {
        if let Source::Icc(bytes) = &self.source {
            return Ok(bytes.to_vec());
        }
        let context = ThreadContext::new();
        let profile = self.open(&context)?;
        profile.icc().map_err(|_| Error::Unusable)
    }

    pub(crate) fn open(&self, context: &ThreadContext) -> Result<LcmsProfile, Error> {
        match &self.source {
            Source::Icc(bytes) => {
                LcmsProfile::new_icc_context(context, bytes).map_err(|_| Error::Malformed)
            }
            Source::Lab => {
                LcmsProfile::new_lab4_context(context, &D50).map_err(|_| Error::Unusable)
            }
            Source::Document(color_space) => document_profile(context, *color_space),
        }
    }

    fn matches(&self, color_space: ColorSpace) -> Result<bool, Error> {
        let context = ThreadContext::new();
        let source = self.open(&context)?;
        let target = Self::document(color_space).open(&context)?;
        let transform: Transform<u8, u8, ThreadContext, _> = Transform::new_flags_context(
            &context,
            &source,
            PixelFormat::RGB_16,
            &target,
            PixelFormat::RGB_16,
            Intent::RelativeColorimetric,
            Flags::NO_CACHE,
        )
        .map_err(|_| Error::Unusable)?;
        let steps = [0u16, 16384, 32768, 49152, 65535];
        let input: Vec<u16> = (0..steps.len().pow(3))
            .flat_map(|index| [index / 25, index / 5 % 5, index % 5].map(|step| steps[step]))
            .collect();
        let mut output = vec![0u16; input.len()];
        transform.transform_pixels(
            bytemuck::cast_slice(&input),
            bytemuck::cast_slice_mut(&mut output),
        );
        Ok(input
            .iter()
            .zip(&output)
            .all(|(before, after)| before.abs_diff(*after) <= 320))
    }
}

const D50: CIExyY = CIExyY {
    x: 0.3457,
    y: 0.3585,
    Y: 1.,
};
const D65: CIExyY = CIExyY {
    x: 0.3127,
    y: 0.3290,
    Y: 1.,
};

const XYZ_TO_LINEAR_SRGB: [[f64; 3]; 3] = [
    [3.1338561, -1.6168667, -0.4906146],
    [-0.9787684, 1.9161415, 0.0334540],
    [0.0719453, -0.2289914, 1.4052427],
];

fn check_header(bytes: &[u8]) -> Result<usize, Error> {
    if bytes.len() > MAX_BYTES {
        return Err(Error::TooLarge);
    }
    let read = |offset: usize| -> Option<usize> {
        Some(u32::from_be_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?) as usize)
    };
    let declared = read(0).ok_or(Error::Truncated)?;
    if declared > MAX_BYTES {
        return Err(Error::TooLarge);
    }
    if declared > bytes.len() {
        return Err(Error::Truncated);
    }
    if declared < HEADER + 4 || bytes.get(36..40) != Some(b"acsp".as_slice()) {
        return Err(Error::Malformed);
    }
    let count = read(HEADER).ok_or(Error::Truncated)?;
    if count > MAX_TAGS || HEADER + 4 + count * 12 > declared {
        return Err(Error::Malformed);
    }
    for index in 0..count {
        let entry = HEADER + 4 + index * 12;
        let offset = read(entry + 4).ok_or(Error::Truncated)?;
        let size = read(entry + 8).ok_or(Error::Truncated)?;
        if offset < HEADER + 4 || offset.checked_add(size).is_none_or(|end| end > declared) {
            return Err(Error::Malformed);
        }
    }
    Ok(declared)
}

fn beyond_srgb(
    context: &ThreadContext,
    profile: &LcmsProfile,
    model: Model,
) -> Result<bool, Error> {
    match model {
        Model::Gray => return Ok(false),
        Model::Lab => return Ok(true),
        Model::Rgb | Model::Cmyk => {}
    }
    let xyz = LcmsProfile::new_xyz_context(context);
    let transform: Transform<u8, u8, ThreadContext, _> = Transform::new_flags_context(
        context,
        profile,
        Layout::new(model, Depth::U16, false).format(),
        &xyz,
        PixelFormat::XYZ_DBL,
        Intent::RelativeColorimetric,
        Flags::NO_CACHE,
    )
    .map_err(|_| Error::Unusable)?;
    let channels = model.channels() as u32;
    let count = 3usize.pow(channels);
    let input: Vec<u16> = (0..count)
        .flat_map(|index| {
            (0..channels).map(move |channel| [0, 32768, 65535][index / 3usize.pow(channel) % 3])
        })
        .collect();
    let mut output = vec![0f64; count * 3];
    transform.transform_pixels(
        bytemuck::cast_slice(&input),
        bytemuck::cast_slice_mut(&mut output),
    );
    if output.iter().any(|value| !value.is_finite()) {
        return Err(Error::Unusable);
    }
    Ok(output.as_chunks::<3>().0.iter().any(|xyz| {
        XYZ_TO_LINEAR_SRGB.iter().any(|row| {
            let linear = row[0] * xyz[0] + row[1] * xyz[1] + row[2] * xyz[2];
            !(-0.02..=1.02).contains(&linear)
        })
    }))
}

fn document_profile(
    context: &ThreadContext,
    color_space: ColorSpace,
) -> Result<LcmsProfile, Error> {
    let primary = |x: f64, y: f64| CIExyY { x, y, Y: 1. };
    let primaries = match color_space {
        ColorSpace::Srgb => CIExyYTRIPLE {
            Red: primary(0.64, 0.33),
            Green: primary(0.30, 0.60),
            Blue: primary(0.15, 0.06),
        },
        ColorSpace::DisplayP3 => CIExyYTRIPLE {
            Red: primary(0.680, 0.320),
            Green: primary(0.265, 0.690),
            Blue: primary(0.150, 0.060),
        },
    };
    let curve =
        ToneCurve::new_parametric(4, &[2.4, 1. / 1.055, 0.055 / 1.055, 1. / 12.92, 0.04045])
            .map_err(|_| Error::Unusable)?;
    let mut profile =
        LcmsProfile::new_rgb_context(context, &D65, &primaries, &[&curve, &curve, &curve])
            .map_err(|_| Error::Unusable)?;
    let text = |value: &str| {
        let mut text = MLU::new(1);
        text.set_text_ascii(value, Locale::new("en_US"));
        text
    };
    let description = text(color_space.label());
    let copyright = text("No copyright, use freely");
    profile.write_tag(TagSignature::ProfileDescriptionTag, Tag::MLU(&description));
    profile.write_tag(TagSignature::CopyrightTag, Tag::MLU(&copyright));
    Ok(profile)
}
