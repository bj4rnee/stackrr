use crate::retouch::StrokeRecord;
use crate::settings::StackSettings;
pub use stackrr_app::project::{EXTENSION, Project, ProjectOutput, ProjectSource};
use stackrr_core::Transform;

/// An output of an opened project, waiting for its sources: the source keys it stacks, its
/// transforms and strokes.
pub struct PendingOutput {
    pub settings: StackSettings,
    pub keys: Vec<usize>,
    pub transforms: Option<Vec<Transform>>,
    pub strokes: Vec<StrokeRecord>,
}
