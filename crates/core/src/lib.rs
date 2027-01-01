macro_rules! by_depth {
    ($depth:expr, $call:ident :: < P > ( $($arg:expr),* )) => {
        match $depth {
            crate::pixel::Depth::Eight => $call::<crate::pixel::Bgra8>($($arg),*),
            crate::pixel::Depth::Sixteen => $call::<crate::pixel::Bgra16>($($arg),*),
        }
    };
    ($depth:expr, $target:ident . $call:ident :: < P > ( $($arg:expr),* )) => {
        match $depth {
            crate::pixel::Depth::Eight => $target.$call::<crate::pixel::Bgra8>($($arg),*),
            crate::pixel::Depth::Sixteen => $target.$call::<crate::pixel::Bgra16>($($arg),*),
        }
    };
}

pub mod layer;
pub mod pixel;
pub mod color_space;
pub mod document;
pub mod operation;
pub mod space;
pub mod projection;
pub mod brush;
pub mod stroke;
pub mod tool;
pub mod selection;
pub mod symmetry;
pub mod tile_store;
