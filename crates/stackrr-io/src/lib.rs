//! Image file input and output.

pub mod animation;
pub mod export;
pub mod glb;
pub mod heif;
pub mod load;
pub mod metadata;
pub mod mp4;
pub mod save;
pub mod transforms;

pub use animation::save_animation;
pub use load::{collect_inputs, is_raw_path, load_frame, read_icc};
pub use metadata::{Metadata, read_metadata};
pub use save::{SaveOptions, create_new, save_gray16, save_image, write_atomic};
