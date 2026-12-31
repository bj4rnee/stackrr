use crate::error::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Raws become temporary DNGs, before the operation itself.
    Convert,
    Analyze,
    Merge,
    Finish,
}

/// Progress sink and cancellation flag for long-running operations.
pub trait Progress: Sync {
    /// `fraction` of the whole operation, `0.0..=1.0`.
    fn report(&self, _stage: Stage, _fraction: f32) {}

    fn is_canceled(&self) -> bool {
        false
    }
}

impl Progress for () {}

pub(crate) fn check(p: &dyn Progress) -> Result<()> {
    if p.is_canceled() { Err(Error::Canceled) } else { Ok(()) }
}
