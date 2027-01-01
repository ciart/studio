use std::io::{BufRead, Seek, SeekFrom};

use anyhow::Result;
use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader, RgbaImage};
use studio_color::{Converter, Depth, Intent, Layout, Model, Order, Profile};
use studio_core::color_space::ColorSpace;
use zune_core::{colorspace::ColorSpace as JpegColor, options::DecoderOptions};
use zune_jpeg::JpegDecoder;

pub fn icc(color_space: ColorSpace) -> Option<Vec<u8>> {
    match color_space {
        ColorSpace::Srgb => None,
        ColorSpace::DisplayP3 => match Profile::document(color_space).icc() {
            Ok(profile) => Some(profile),
            Err(error) => {
                eprintln!("{} 프로파일 생성 실패: {error}", color_space.label());
                None
            }
        },
    }
}

pub fn decode(reader: ImageReader<impl BufRead + Seek>) -> Result<(RgbaImage, ColorSpace)> {
    let mut reader = reader.with_guessed_format()?;
    if reader.format() == Some(ImageFormat::Jpeg) {
        let mut inner = reader.into_inner();
        let start = inner.stream_position()?;
        let cmyk = cmyk_jpeg(&mut inner);
        inner.seek(SeekFrom::Start(start))?;
        match cmyk {
            Ok(Some(decoded)) => return Ok(decoded),
            Ok(None) => {}
            Err(error) => eprintln!("CMYK JPEG 변환 실패: {error:#}"),
        }
        reader = ImageReader::with_format(inner, ImageFormat::Jpeg);
    }
    reader.no_limits();
    let mut decoder = reader.into_decoder()?;
    let profile = decoder.icc_profile().ok().flatten();
    let image = DynamicImage::from_decoder(decoder)?;
    let Some(profile) = profile else {
        return Ok((image.into_rgba8(), ColorSpace::Srgb));
    };
    let profile = match Profile::from_icc(&profile) {
        Ok(profile) => profile,
        Err(error) => {
            eprintln!("ICC 프로파일 무시: {error}");
            return Ok((image.into_rgba8(), ColorSpace::Srgb));
        }
    };
    if let Some(color_space) = profile.equivalent_space() {
        return Ok((image.into_rgba8(), color_space));
    }
    let color_space = profile.suggested_space();
    match transform(&image, &profile, color_space) {
        Ok(converted) => Ok((converted, color_space)),
        Err(error) => {
            eprintln!("ICC 변환 실패: {error}");
            Ok((image.into_rgba8(), ColorSpace::Srgb))
        }
    }
}

pub fn convert(image: &mut RgbaImage, from: ColorSpace, to: ColorSpace) {
    let width = image.width().max(1) as usize;
    convert_pixels(image, width, false, from, to);
}

pub fn convert_pixels(pixels: &mut [u8], width: usize, wide: bool, from: ColorSpace, to: ColorSpace) {
    if from == to || pixels.is_empty() {
        return;
    }
    let (depth, order) = if wide { (Depth::U16, Order::Rgba16) } else { (Depth::U8, Order::Rgba) };
    let mut converted = vec![0; pixels.len()];
    let result = Converter::new(
        &Profile::document(from),
        Layout::new(Model::Rgb, depth, true),
        to,
        order,
        Intent::RelativeColorimetric,
    )
    .and_then(|converter| converter.convert_rows(pixels, &mut converted, width));
    match result {
        Ok(()) => pixels.copy_from_slice(&converted),
        Err(error) => eprintln!("색역 변환 실패: {error}"),
    }
}

fn cmyk_jpeg(reader: impl BufRead + Seek) -> Result<Option<(RgbaImage, ColorSpace)>> {
    let mut decoder = JpegDecoder::new(reader);
    decoder.decode_headers()?;
    let color = decoder.input_colorspace();
    if !matches!(color, Some(JpegColor::CMYK | JpegColor::YCCK)) {
        return Ok(None);
    }
    let Some(profile) = decoder.icc_profile() else {
        return Ok(None);
    };
    let profile = match Profile::from_icc(&profile) {
        Ok(profile) if profile.model() == Model::Cmyk => profile,
        Ok(_) => return Ok(None),
        Err(error) => {
            eprintln!("ICC 프로파일 무시: {error}");
            return Ok(None);
        }
    };
    let Some(info) = decoder.info() else {
        return Ok(None);
    };
    let (width, height) = (info.width as u32, info.height as u32);
    let options = DecoderOptions::default()
        .set_max_width(usize::MAX)
        .set_max_height(usize::MAX)
        .jpeg_set_out_colorspace(color.unwrap_or(JpegColor::CMYK));
    decoder.set_options(options);
    let mut pixels = decoder.decode()?;
    if color == Some(JpegColor::YCCK) {
        pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| {
            let [y, cb, cr, _] = pixel.map(f32::from);
            let channel = |value: f32| 255 - value.round().clamp(0., 255.) as u8;
            pixel[0] = channel(y + 1.402 * (cr - 128.));
            pixel[1] = channel(y - 0.344136 * (cb - 128.) - 0.714136 * (cr - 128.));
            pixel[2] = channel(y + 1.772 * (cb - 128.));
        });
    }
    let color_space = profile.suggested_space();
    let layout = Layout::new(Model::Cmyk, Depth::U8, false).inverted();
    let mut output = vec![0; width as usize * height as usize * 4];
    if !output.is_empty() {
        Converter::new(
            &profile,
            layout,
            color_space,
            Order::Rgba,
            Intent::RelativeColorimetric,
        )?
        .convert_rows(&pixels, &mut output, width as usize)?;
    }
    let image = RgbaImage::from_raw(width, height, output).ok_or(studio_color::Error::Length)?;
    Ok(Some((image, color_space)))
}

pub(crate) fn transform(
    image: &DynamicImage,
    profile: &Profile,
    color_space: ColorSpace,
) -> Result<RgbaImage, studio_color::Error> {
    let (width, height) = (image.width(), image.height());
    let output = transform_pixels(image, profile, color_space, Order::Rgba)?;
    RgbaImage::from_raw(width, height, output).ok_or(studio_color::Error::Length)
}

pub(crate) fn transform_pixels(
    image: &DynamicImage,
    profile: &Profile,
    color_space: ColorSpace,
    order: Order,
) -> Result<Vec<u8>, studio_color::Error> {
    let gray = matches!(
        image,
        DynamicImage::ImageLuma8(_)
            | DynamicImage::ImageLumaA8(_)
            | DynamicImage::ImageLuma16(_)
            | DynamicImage::ImageLumaA16(_)
    );
    let model = profile.model();
    let expanded;
    let image = match (model, gray) {
        (Model::Gray, true) | (Model::Rgb, false) => image,
        (Model::Rgb, true) => {
            expanded = DynamicImage::ImageRgba16(image.to_rgba16());
            &expanded
        }
        _ => return Err(studio_color::Error::ModelMismatch),
    };
    let wide = |model, alpha| Layout::new(model, Depth::U16, alpha);
    let narrow = |model, alpha| Layout::new(model, Depth::U8, alpha);
    let fallback;
    let (layout, pixels): (Layout, &[u8]) = match image {
        DynamicImage::ImageLuma8(image) => (narrow(Model::Gray, false), image.as_raw()),
        DynamicImage::ImageLumaA8(image) => (narrow(Model::Gray, true), image.as_raw()),
        DynamicImage::ImageRgb8(image) => (narrow(Model::Rgb, false), image.as_raw()),
        DynamicImage::ImageRgba8(image) => (narrow(Model::Rgb, true), image.as_raw()),
        DynamicImage::ImageLuma16(image) => (
            wide(Model::Gray, false),
            bytemuck::cast_slice(image.as_raw()),
        ),
        DynamicImage::ImageLumaA16(image) => (
            wide(Model::Gray, true),
            bytemuck::cast_slice(image.as_raw()),
        ),
        DynamicImage::ImageRgb16(image) => (
            wide(Model::Rgb, false),
            bytemuck::cast_slice(image.as_raw()),
        ),
        DynamicImage::ImageRgba16(image) => {
            (wide(Model::Rgb, true), bytemuck::cast_slice(image.as_raw()))
        }
        image if model == Model::Rgb => {
            fallback = image.to_rgba16();
            (
                wide(Model::Rgb, true),
                bytemuck::cast_slice(fallback.as_raw()),
            )
        }
        _ => return Err(studio_color::Error::ModelMismatch),
    };
    let (width, height) = (image.width(), image.height());
    let mut output = vec![0; width as usize * height as usize * order.bytes_per_pixel()];
    if !output.is_empty() {
        Converter::new(
            profile,
            layout,
            color_space,
            order,
            Intent::RelativeColorimetric,
        )?
        .convert_rows(pixels, &mut output, width as usize)?;
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};

    use super::*;

    fn png(
        bytes: &[u8],
        width: u32,
        color: ExtendedColorType,
        profile: Option<Vec<u8>>,
    ) -> Vec<u8> {
        let mut png = Vec::new();
        let mut encoder = PngEncoder::new(&mut png);
        if let Some(profile) = profile {
            encoder.set_icc_profile(profile).unwrap();
        }
        let height = (bytes.len() * 8 / color.bits_per_pixel() as usize) as u32 / width;
        encoder.write_image(bytes, width, height, color).unwrap();
        png
    }

    fn open(png: &[u8]) -> (RgbaImage, ColorSpace) {
        decode(ImageReader::new(Cursor::new(png))).unwrap()
    }

    #[test]
    fn known_profiles_keep_pixels() {
        let pixels = [10, 200, 30, 255];
        let (image, color_space) = open(&png(
            &pixels,
            1,
            ExtendedColorType::Rgba8,
            icc(ColorSpace::DisplayP3),
        ));
        assert_eq!(color_space, ColorSpace::DisplayP3);
        assert_eq!(image.as_raw(), &pixels);
        assert_eq!(
            open(&png(&pixels, 1, ExtendedColorType::Rgba8, None)).1,
            ColorSpace::Srgb
        );
    }

    #[test]
    fn foreign_profiles_are_converted() {
        let white = |x, y| lcms2::CIExyY { x, y, Y: 1. };
        let curve = lcms2::ToneCurve::new(563. / 256.);
        let adobe = lcms2::Profile::new_rgb(
            &white(0.3127, 0.3290),
            &lcms2::CIExyYTRIPLE {
                Red: white(0.64, 0.33),
                Green: white(0.21, 0.71),
                Blue: white(0.15, 0.06),
            },
            &[&curve, &curve, &curve],
        )
        .unwrap()
        .icc()
        .unwrap();
        let (image, color_space) = open(&png(
            &[0, 255, 0, 255, 255, 255],
            2,
            ExtendedColorType::Rgb8,
            Some(adobe),
        ));
        assert_eq!(color_space, ColorSpace::DisplayP3);
        let pixels = image.as_raw();
        assert!(
            pixels[1] > 240 && pixels[2] > 0 && pixels[3] == 255,
            "{pixels:?}"
        );
        assert_eq!(pixels[4..], [255, 255, 255, 255]);

        let gray = lcms2::Profile::new_gray(&white(0.3457, 0.3585), &lcms2::ToneCurve::new(1.))
            .unwrap()
            .icc()
            .unwrap();
        let samples: Vec<u8> = [0u16, 0x3000, 65535]
            .iter()
            .flat_map(|value| value.to_ne_bytes())
            .collect();
        let (image, color_space) = open(&png(&samples, 3, ExtendedColorType::L16, Some(gray)));
        assert_eq!(color_space, ColorSpace::Srgb);
        let pixels = image.as_raw();
        assert_eq!(pixels[..4], [0, 0, 0, 255]);
        assert!(
            (110..=130).contains(&pixels[4]) && pixels[4] == pixels[5] && pixels[5] == pixels[6],
            "{pixels:?}"
        );
        assert_eq!(pixels[8..], [255, 255, 255, 255]);
    }

    #[test]
    fn broken_profiles_fall_back_to_srgb() {
        let mut profile = icc(ColorSpace::DisplayP3).unwrap();
        profile[36] = 0;
        let pixels = [1, 2, 3, 4];
        let (image, color_space) = open(&png(&pixels, 1, ExtendedColorType::Rgba8, Some(profile)));
        assert_eq!(color_space, ColorSpace::Srgb);
        assert_eq!(image.as_raw(), &pixels);
    }

    #[test]
    fn display_p3_paste_into_srgb() {
        let mut image = RgbaImage::from_raw(1, 1, vec![255, 0, 0, 128]).unwrap();
        convert(&mut image, ColorSpace::DisplayP3, ColorSpace::Srgb);
        assert_eq!(image.as_raw()[1..], [0, 0, 128]);
        assert_eq!(image.as_raw()[0], 255);
    }
}
