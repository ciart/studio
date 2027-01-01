use lcms2::{DisallowCache, Flags, PixelFormat, ThreadContext, Transform};
use studio_core::color_space::ColorSpace;

use crate::{convert::Intent, error::Error, profile::Profile};

pub fn proof_lut(
    document: ColorSpace,
    proof: &Profile,
    intent: Intent,
    size: usize,
) -> Result<Vec<u16>, Error> {
    if !(2..=65).contains(&size) {
        return Err(Error::Length);
    }
    let context = ThreadContext::new();
    let transform: Transform<u8, u8, ThreadContext, DisallowCache> = {
        let space = Profile::document(document);
        let input = space.open(&context)?;
        let output = space.open(&context)?;
        let proofing = proof.open(&context)?;
        Transform::new_proofing_context(
            &context,
            &input,
            PixelFormat::RGB_16,
            &output,
            PixelFormat::RGBA_16,
            &proofing,
            intent.into(),
            lcms2::Intent::RelativeColorimetric,
            Flags::NO_CACHE | Flags::SOFT_PROOFING | Flags::BLACKPOINT_COMPENSATION,
        )
        .map_err(|_| Error::Unusable)?
    };
    let step = |index: usize| ((index * 65535 + (size - 1) / 2) / (size - 1)) as u16;
    let input: Vec<u16> = (0..size.pow(3))
        .flat_map(|index| [step(index % size), step(index / size % size), step(index / (size * size))])
        .collect();
    let mut output = vec![u16::MAX; size.pow(3) * 4];
    transform.transform_pixels(
        bytemuck::cast_slice(&input),
        bytemuck::cast_slice_mut(&mut output),
    );
    Ok(output)
}
