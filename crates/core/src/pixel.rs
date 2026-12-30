pub trait Pixel: Copy + PartialEq + 'static {
    const TRANSPARENT: Self;

    fn is_transparent(&self) -> bool;
}

#[derive(Clone, Copy, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct Bgra8 {
    pub b: u8,
    pub g: u8,
    pub r: u8,
    pub a: u8,
}

impl Bgra8 {
    pub fn as_bytes(pixels: &[Self]) -> &[u8] {
        bytemuck::cast_slice(pixels)
    }
}

impl Pixel for Bgra8 {
    const TRANSPARENT: Self = Self { b: 0, g: 0, r: 0, a: 0 };

    fn is_transparent(&self) -> bool {
        self.a == 0
    }
}
