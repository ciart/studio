use std::{num::NonZeroUsize, thread};

use lcms2::{DisallowCache, Flags, ThreadContext, Transform};
use studio_core::color_space::ColorSpace;

use crate::{
    error::Error,
    layout::{Layout, Order},
    profile::Profile,
};

const CHUNK_PIXELS: usize = 1 << 20;
const MIN_BAND_PIXELS: usize = 1 << 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Intent {
    Perceptual,
    #[default]
    RelativeColorimetric,
    Saturation,
    AbsoluteColorimetric,
}

impl From<Intent> for lcms2::Intent {
    fn from(intent: Intent) -> Self {
        match intent {
            Intent::Perceptual => Self::Perceptual,
            Intent::RelativeColorimetric => Self::RelativeColorimetric,
            Intent::Saturation => Self::Saturation,
            Intent::AbsoluteColorimetric => Self::AbsoluteColorimetric,
        }
    }
}

pub struct Converter {
    transform: Transform<u8, u8, ThreadContext, DisallowCache>,
    _context: ThreadContext,
    source: Profile,
    layout: Layout,
    target: ColorSpace,
    order: Order,
    intent: Intent,
}

impl Converter {
    pub fn new(
        source: &Profile,
        layout: Layout,
        target: ColorSpace,
        order: Order,
        intent: Intent,
    ) -> Result<Self, Error> {
        if layout.model != source.model() {
            return Err(Error::ModelMismatch);
        }
        let context = ThreadContext::new();
        let transform = {
            let input = source.open(&context)?;
            let output = Profile::document(target).open(&context)?;
            let mut flags = Flags::NO_CACHE | Flags::BLACKPOINT_COMPENSATION;
            if layout.alpha {
                flags = flags | Flags::COPY_ALPHA;
            }
            Transform::new_flags_context(
                &context,
                &input,
                layout.format(),
                &output,
                order.format(),
                intent.into(),
                flags,
            )
            .map_err(|_| Error::Unusable)?
        };
        Ok(Self {
            transform,
            _context: context,
            source: source.clone(),
            layout,
            target,
            order,
            intent,
        })
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    pub fn convert(&self, source: &[u8], target: &mut [u8]) -> Result<(), Error> {
        let bytes = self.layout.bytes_per_pixel();
        let out = self.order.bytes_per_pixel();
        if !source.len().is_multiple_of(bytes) || target.len() != source.len() / bytes * out {
            return Err(Error::Length);
        }
        if !self.layout.alpha {
            target
                .chunks_exact_mut(out)
                .for_each(|pixel| pixel[out / 4 * 3..].fill(u8::MAX));
        }
        for (source, target) in source
            .chunks(CHUNK_PIXELS * bytes)
            .zip(target.chunks_mut(CHUNK_PIXELS * out))
        {
            self.transform.transform_pixels(source, target);
        }
        Ok(())
    }

    pub fn convert_rows(
        &self,
        pixels: &[u8],
        output: &mut [u8],
        row_pixels: usize,
    ) -> Result<(), Error> {
        let bytes = self.layout.bytes_per_pixel();
        let out = self.order.bytes_per_pixel();
        let count = pixels.len() / bytes;
        if row_pixels == 0
            || !pixels.len().is_multiple_of(row_pixels * bytes)
            || output.len() != count * out
        {
            return Err(Error::Length);
        }
        let rows = count / row_pixels;
        let workers = thread::available_parallelism()
            .map_or(1, NonZeroUsize::get)
            .min(count / MIN_BAND_PIXELS)
            .clamp(1, rows.max(1));
        if workers == 1 {
            return self.convert(pixels, output);
        }
        let band = rows.div_ceil(workers) * row_pixels;
        let mut bands = pixels.chunks(band * bytes).zip(output.chunks_mut(band * out));
        let Some((first_pixels, first_output)) = bands.next() else {
            return Ok(());
        };
        let (source, layout, target, order, intent) = (
            &self.source,
            self.layout,
            self.target,
            self.order,
            self.intent,
        );
        thread::scope(|scope| {
            let tasks: Vec<_> = bands
                .map(|(pixels, output)| {
                    scope.spawn(move || {
                        Self::new(source, layout, target, order, intent)?.convert(pixels, output)
                    })
                })
                .collect();
            self.convert(first_pixels, first_output)?;
            tasks
                .into_iter()
                .try_for_each(|task| task.join().unwrap_or(Err(Error::Unusable)))
        })
    }
}
