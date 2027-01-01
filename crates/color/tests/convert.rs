use lcms2::{CIExyY, CIExyYTRIPLE, ToneCurve};
use studio_color::{Converter, Depth, Error, Intent, Layout, Model, Order, Profile};
use studio_core::color_space::ColorSpace;

fn adobe_rgb() -> Vec<u8> {
    let primary = |x: f64, y: f64| CIExyY { x, y, Y: 1. };
    let curve = ToneCurve::new(563. / 256.);
    lcms2::Profile::new_rgb(
        &primary(0.3127, 0.3290),
        &CIExyYTRIPLE {
            Red: primary(0.64, 0.33),
            Green: primary(0.21, 0.71),
            Blue: primary(0.15, 0.06),
        },
        &[&curve, &curve, &curve],
    )
    .unwrap()
    .icc()
    .unwrap()
}

fn gray() -> Vec<u8> {
    lcms2::Profile::new_gray(
        &CIExyY {
            x: 0.3457,
            y: 0.3585,
            Y: 1.,
        },
        &ToneCurve::new(2.2),
    )
    .unwrap()
    .icc()
    .unwrap()
}

fn cmyk() -> Vec<u8> {
    let fixed = |value: f64| ((value * 65536.).round() as i32).to_be_bytes();
    let mut lut = b"mft1\0\0\0\0".to_vec();
    lut.extend([4, 3, 2, 0]);
    for (row, column) in (0..3).flat_map(|row| (0..3).map(move |column| (row, column))) {
        lut.extend(fixed(if row == column { 1. } else { 0. }));
    }
    for _ in 0..4 {
        lut.extend(0..=255u8);
    }
    for index in 0..16 {
        let ink = |channel: u32| ((index >> (3 - channel)) & 1) as f64;
        let (c, m, y, k) = (ink(0), ink(1), ink(2), ink(3));
        let light = (1. - k) * (1. - 0.3 * c - 0.4 * m - 0.1 * y);
        lut.extend([
            (255. * light).round() as u8,
            (128. + 50. * (m - c)).round() as u8,
            (128. + 60. * (y - 0.5 * (c + m))).round() as u8,
        ]);
    }
    for _ in 0..3 {
        lut.extend(0..=255u8);
    }
    let mut white = b"XYZ \0\0\0\0".to_vec();
    [0.9642, 1., 0.8249]
        .iter()
        .for_each(|value| white.extend(fixed(*value)));
    let tags: [(&[u8; 4], Vec<u8>); 2] = [(b"A2B0", lut), (b"wtpt", white)];
    let mut table = Vec::new();
    let mut data = Vec::new();
    let first = 128 + 4 + 12 * tags.len();
    for (signature, tag) in &tags {
        table.extend(*signature);
        table.extend(((first + data.len()) as u32).to_be_bytes());
        table.extend((tag.len() as u32).to_be_bytes());
        data.extend(tag);
        data.resize(data.len().next_multiple_of(4), 0);
    }
    let size = first + data.len();
    let mut profile = Vec::new();
    profile.extend((size as u32).to_be_bytes());
    profile.extend([0; 4]);
    profile.extend([2, 0x10, 0, 0]);
    profile.extend(b"prtrCMYKLab ");
    profile.extend([0; 12]);
    profile.extend(b"acsp");
    profile.extend([0; 28]);
    [0.9642, 1., 0.8249]
        .iter()
        .for_each(|value| profile.extend(fixed(*value)));
    profile.extend([0; 48]);
    profile.extend((tags.len() as u32).to_be_bytes());
    profile.extend(table);
    profile.extend(data);
    profile
}

fn convert(profile: &Profile, layout: Layout, target: ColorSpace, pixels: &[u8]) -> Vec<u8> {
    let converter =
        Converter::new(profile, layout, target, Order::Rgba, Intent::default()).unwrap();
    let mut output = vec![0; pixels.len() / layout.bytes_per_pixel() * 4];
    converter.convert(pixels, &mut output).unwrap();
    output
}

fn close(found: &[u8], expected: &[u8], tolerance: u8) -> bool {
    found.len() == expected.len()
        && found
            .iter()
            .zip(expected)
            .all(|(found, expected)| found.abs_diff(*expected) <= tolerance)
}

#[test]
fn document_profiles_are_recognised() {
    for color_space in ColorSpace::ALL {
        let bytes = Profile::document(color_space).icc().unwrap();
        let profile = Profile::from_icc(&bytes).unwrap();
        assert_eq!(profile.model(), Model::Rgb);
        assert_eq!(profile.equivalent_space(), Some(color_space));
        assert_eq!(profile.suggested_space(), color_space);
    }
}

#[test]
fn srgb_red_lands_inside_display_p3() {
    let profile = Profile::from_icc(&Profile::document(ColorSpace::Srgb).icc().unwrap()).unwrap();
    let output = convert(
        &profile,
        Layout::new(Model::Rgb, Depth::U8, true),
        ColorSpace::DisplayP3,
        &[255, 0, 0, 200, 255, 255, 255, 255],
    );
    assert!(
        close(&output, &[234, 51, 35, 200, 255, 255, 255, 255], 1),
        "{output:?}"
    );
}

#[test]
fn adobe_rgb_is_wide_and_converted() {
    let profile = Profile::from_icc(&adobe_rgb()).unwrap();
    assert_eq!(profile.equivalent_space(), None);
    assert_eq!(profile.suggested_space(), ColorSpace::DisplayP3);
    let output = convert(
        &profile,
        Layout::new(Model::Rgb, Depth::U8, false),
        ColorSpace::DisplayP3,
        &[0, 0, 0, 255, 255, 255, 0, 255, 0],
    );
    assert!(
        close(&output[..8], &[0, 0, 0, 255, 255, 255, 255, 255], 1),
        "{output:?}"
    );
    assert!(
        output[9] > 240 && output[10] > 0 && output[11] == 255,
        "{output:?}"
    );
}

#[test]
fn sixteen_bit_big_endian_gray_with_alpha() {
    let profile = Profile::from_icc(&gray()).unwrap();
    assert_eq!(profile.model(), Model::Gray);
    assert_eq!(profile.suggested_space(), ColorSpace::Srgb);
    let pixels: Vec<u8> = [0xffffu16, 0x8080, 0, 0xffff]
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect();
    let output = convert(
        &profile,
        Layout::new(Model::Gray, Depth::U16Be, true),
        ColorSpace::Srgb,
        &pixels,
    );
    assert!(
        close(&output, &[255, 255, 255, 128, 0, 0, 0, 255], 1),
        "{output:?}"
    );
}

#[test]
fn lab_white_and_black() {
    let profile = Profile::lab();
    assert_eq!(profile.suggested_space(), ColorSpace::DisplayP3);
    let output = convert(
        &profile,
        Layout::new(Model::Lab, Depth::U8, false),
        ColorSpace::Srgb,
        &[255, 128, 128, 0, 128, 128],
    );
    assert!(
        close(&output, &[255, 255, 255, 255, 0, 0, 0, 255], 2),
        "{output:?}"
    );
}

#[test]
fn cmyk_plain_and_inverted() {
    let profile = Profile::from_icc(&cmyk()).unwrap();
    assert_eq!(profile.model(), Model::Cmyk);
    let layout = Layout::new(Model::Cmyk, Depth::U8, false);
    let plain = convert(
        &profile,
        layout,
        ColorSpace::Srgb,
        &[0, 0, 0, 0, 0, 0, 0, 255],
    );
    let inverted = convert(
        &profile,
        layout.inverted(),
        ColorSpace::Srgb,
        &[255, 255, 255, 255, 255, 255, 255, 0],
    );
    assert!(
        close(&plain, &[255, 255, 255, 255, 0, 0, 0, 255], 3),
        "{plain:?}"
    );
    assert_eq!(plain, inverted);
}

#[test]
fn bgra_order_and_parallel_bands_match() {
    let profile = Profile::from_icc(&adobe_rgb()).unwrap();
    let layout = Layout::new(Model::Rgb, Depth::U8, true);
    let (width, height) = (512, 700);
    let pixels: Vec<u8> = (0..width * height * 4)
        .map(|index| (index * 7 % 251) as u8)
        .collect();
    let converter = Converter::new(
        &profile,
        layout,
        ColorSpace::DisplayP3,
        Order::Bgra,
        Intent::default(),
    )
    .unwrap();
    let mut single = vec![0; pixels.len()];
    converter.convert(&pixels, &mut single).unwrap();
    let mut banded = vec![0; pixels.len()];
    converter.convert_rows(&pixels, &mut banded, width).unwrap();
    assert_eq!(single, banded);
    let rgba = convert(&profile, layout, ColorSpace::DisplayP3, &pixels[..4]);
    assert_eq!(
        [single[2], single[1], single[0], single[3]],
        [rgba[0], rgba[1], rgba[2], rgba[3]]
    );
}

#[test]
fn rejects_wrong_lengths_and_models() {
    let profile = Profile::from_icc(&gray()).unwrap();
    let rgb = Layout::new(Model::Rgb, Depth::U8, false);
    assert!(matches!(
        Converter::new(
            &profile,
            rgb,
            ColorSpace::Srgb,
            Order::Rgba,
            Intent::default()
        ),
        Err(Error::ModelMismatch)
    ));
    let gray = Layout::new(Model::Gray, Depth::U16, false);
    let converter = Converter::new(
        &profile,
        gray,
        ColorSpace::Srgb,
        Order::Rgba,
        Intent::default(),
    )
    .unwrap();
    assert_eq!(converter.convert(&[0; 3], &mut [0; 4]), Err(Error::Length));
    assert_eq!(converter.convert(&[0; 4], &mut [0; 4]), Err(Error::Length));
    let mut output = [0; 8];
    assert_eq!(
        converter.convert_rows(&[0; 4], &mut output, 3),
        Err(Error::Length)
    );
}

#[test]
fn rejects_broken_profiles() {
    let valid = adobe_rgb();
    let with = |edit: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = valid.clone();
        edit(&mut bytes);
        Profile::from_icc(&bytes).map(|_| ())
    };
    assert_eq!(Profile::from_icc(&[]).map(|_| ()), Err(Error::Truncated));
    assert_eq!(with(&|bytes| bytes.truncate(100)), Err(Error::Truncated));
    assert_eq!(
        with(&|bytes| bytes.truncate(bytes.len() - 1)),
        Err(Error::Truncated)
    );
    assert_eq!(with(&|bytes| bytes[36] = b'x'), Err(Error::Malformed));
    assert_eq!(
        with(&|bytes| bytes[128..132].copy_from_slice(&5000u32.to_be_bytes())),
        Err(Error::Malformed)
    );
    assert_eq!(
        with(&|bytes| bytes[136..140].copy_from_slice(&u32::MAX.to_be_bytes())),
        Err(Error::Malformed)
    );
    assert_eq!(
        with(&|bytes| bytes[0..4].copy_from_slice(&u32::MAX.to_be_bytes())),
        Err(Error::TooLarge)
    );
    assert_eq!(
        Profile::from_icc(&vec![0; 40 << 20]).map(|_| ()),
        Err(Error::TooLarge)
    );
    assert_eq!(
        with(&|bytes| bytes[12..16].copy_from_slice(b"link")),
        Err(Error::UnsupportedClass)
    );
    assert_eq!(
        with(&|bytes| bytes[16..20].copy_from_slice(b"HSV ")),
        Err(Error::UnsupportedModel)
    );
}

#[test]
fn survives_corrupted_profiles() {
    let sources = [adobe_rgb(), gray(), cmyk()];
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut accepted = 0;
    for round in 0..1200 {
        let mut bytes = sources[round % sources.len()].clone();
        for _ in 0..1 + next() % 8 {
            let index = next() as usize % bytes.len();
            bytes[index] = next() as u8;
        }
        let Ok(profile) = Profile::from_icc(&bytes) else {
            continue;
        };
        accepted += 1;
        let _ = profile.equivalent_space();
        let layout = Layout::new(profile.model(), Depth::U8, true);
        let Ok(converter) = Converter::new(
            &profile,
            layout,
            ColorSpace::DisplayP3,
            Order::Bgra,
            Intent::default(),
        ) else {
            continue;
        };
        let pixels: Vec<u8> = (0..layout.bytes_per_pixel() * 64)
            .map(|_| next() as u8)
            .collect();
        let mut output = vec![0; 64 * 4];
        converter.convert(&pixels, &mut output).unwrap();
    }
    assert!(accepted > 0);
}

#[test]
fn proof_lut_through_same_space_is_identity() {
    let size = 9;
    let lut = studio_color::proof_lut(
        ColorSpace::DisplayP3,
        &Profile::document(ColorSpace::DisplayP3),
        Intent::default(),
        size,
    )
    .unwrap();
    assert_eq!(lut.len(), size * size * size * 4);
    let step = |index: usize| (index * 65535 + (size - 1) / 2) / (size - 1);
    for (index, entry) in lut.chunks(4).enumerate() {
        let expected = [step(index % size), step(index / size % size), step(index / (size * size))];
        for (found, expected) in entry.iter().zip(expected) {
            assert!((*found as i32 - expected as i32).abs() <= 80, "{index} {entry:?}");
        }
        assert_eq!(entry[3], u16::MAX);
    }
}

#[test]
fn proof_lut_rejects_input_only_profiles_and_bad_sizes() {
    let profile = Profile::from_icc(&cmyk()).unwrap();
    assert_eq!(
        studio_color::proof_lut(ColorSpace::Srgb, &profile, Intent::default(), 17),
        Err(Error::Unusable)
    );
    assert_eq!(
        studio_color::proof_lut(ColorSpace::Srgb, &Profile::lab(), Intent::default(), 1),
        Err(Error::Length)
    );
}
