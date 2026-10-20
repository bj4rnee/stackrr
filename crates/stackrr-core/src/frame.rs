use crate::error::Result;
use crate::image::{Image, Plane16};

/// A decoded source frame.
#[derive(Clone, Debug)]
pub struct Frame {
    /// Colour in `[0, 1]`, or the four CFA planes of a raw frame.
    pub image: Image,
    /// Bit depth of the source file (8, 16, or 32 for float).
    pub bits: u8,
    /// Precomputed grey image for alignment and the focus measure, with its scale relative to
    /// `image`. Without it the grey image is derived from `image` at half size.
    pub detect: Option<(Plane16, f32)>,
    /// Sample phase per channel in pixels, for channels on shifted lattices (CFA planes).
    pub phases: Option<Vec<[f32; 2]>>,
    pub encoding: Encoding,
}

impl Frame {
    pub fn new(image: Image, bits: u8) -> Self {
        Self { image, bits, detect: None, phases: None, encoding: Encoding::Plain }
    }
}

/// How sample values relate to linear light; decides how a brightness factor is applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoding {
    /// The factor multiplies the stored values.
    Plain,
    /// `z = ((x + p)/(1 + p))^(1/γ)` with linear `x`; a factor `b` measured on gamma-encoded grey
    /// becomes `x * b^γ` in linear light.
    PedestalGamma { pedestal: f32, gamma: f32 },
}

impl Encoding {
    #[inline]
    pub fn apply_gain(&self, z: f32, b: f32) -> f32 {
        match *self {
            Encoding::Plain => z * b,
            Encoding::PedestalGamma { pedestal: p, gamma: g } => {
                let x = z.max(0.0).powf(g) * (1.0 + p) - p;
                (((x * b.powf(g)) + p) / (1.0 + p)).max(0.0).powf(1.0 / g)
            }
        }
    }
}

/// Random-access frame provider. Depth-map methods read every frame twice.
pub trait FrameSource: Sync {
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn load(&self, index: usize) -> Result<Frame>;
}

pub struct MemSource(pub Vec<Frame>);

impl FrameSource for MemSource {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn load(&self, index: usize) -> Result<Frame> {
        Ok(self.0[index].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pedestal_gain_matches_linear_gain() {
        let e = Encoding::PedestalGamma { pedestal: 0.05, gamma: 2.2 };
        let x: f32 = 0.3;
        let z = ((x + 0.05) / 1.05).powf(1.0 / 2.2);
        let z2 = e.apply_gain(z, 1.1);
        let x2 = z2.powf(2.2) * 1.05 - 0.05;
        assert!((x2 - x * 1.1f32.powf(2.2)).abs() < 1e-5);
    }
}
