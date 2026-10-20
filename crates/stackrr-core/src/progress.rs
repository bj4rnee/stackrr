use crate::error::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Analyse,
    Merge,
    Finish,
}

/// Progress sink and cancellation flag for long-running operations.
pub trait Progress: Sync {
    /// `fraction` of the whole operation, `0.0..=1.0`.
    fn report(&self, _stage: Stage, _fraction: f32) {}

    fn is_cancelled(&self) -> bool {
        false
    }
}

impl Progress for () {}

pub(crate) fn check(p: &dyn Progress) -> Result<()> {
    if p.is_cancelled() { Err(Error::Cancelled) } else { Ok(()) }
}
