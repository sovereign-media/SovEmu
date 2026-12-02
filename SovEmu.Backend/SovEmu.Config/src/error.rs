//! A setting that cannot be read: its message names the variable and what it should be.

/// A setting that cannot be read, said for the admin who set it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub(crate) type Result<T> = std::result::Result<T, Error>;

/// Returns an [`Error`] with a formatted message.
macro_rules! bail {
    ($($arg:tt)*) => {
        return Err($crate::error::Error(format!($($arg)*)))
    };
}
pub(crate) use bail;

/// A message for what went wrong, as `anyhow`'s `Context` gives one.
pub(crate) trait Context<T> {
    fn with_context<F: FnOnce() -> String>(self, message: F) -> Result<T>;
}

impl<T> Context<T> for Option<T> {
    fn with_context<F: FnOnce() -> String>(self, message: F) -> Result<T> {
        self.ok_or_else(|| Error(message()))
    }
}

impl<T, E: std::fmt::Display> Context<T> for std::result::Result<T, E> {
    fn with_context<F: FnOnce() -> String>(self, message: F) -> Result<T> {
        self.map_err(|e| Error(format!("{}: {e}", message())))
    }
}
