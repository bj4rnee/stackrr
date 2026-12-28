//! Focus stacking algorithms without I/O.

pub mod align;
pub mod blur;
pub mod chroma;
pub mod color;
pub mod depth;
pub mod detail;
pub mod energy;
pub mod error;
pub mod focus;
pub mod frame;
pub mod image;
pub mod metrics;
pub mod model;
pub mod params;
pub mod progress;
pub mod pyramid;
pub mod relief;
pub mod resample;
pub mod retouch;
pub mod stack;
pub mod tone;

pub use align::{Limits, Rect, Transform};
pub use error::{Error, Result};
pub use frame::{Analysis, Encoding, Frame, FrameSource, MemSource, Prefetch, Request, Tabulated};
pub use image::{Image, Image16, Orientation, Plane16};
pub use params::{Fixes, Method, Params};
pub use progress::{Progress, Stage};
pub use stack::{Alignment, StackOutput, Warning, align_frames, stack};
