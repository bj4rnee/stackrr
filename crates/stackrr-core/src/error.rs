#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("empty stack")]
    EmptyStack,
    #[error("frame {frame} is {}\u{d7}{}, expected {}\u{d7}{}", found.0, found.1, expected.0, expected.1)]
    SizeMismatch { frame: usize, expected: (usize, usize), found: (usize, usize) },
    #[error("no transform for frame {0}")]
    MissingTransform(usize),
    #[error("canceled")]
    Canceled,
    #[error(transparent)]
    Source(Box<dyn std::error::Error + Send + Sync>),
}

impl Error {
    pub fn source(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Error::Source(e.into())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
