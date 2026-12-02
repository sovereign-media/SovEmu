//! What can go wrong, as kinds the API maps onto its own errors (`extensions.code`). The message
//! is written for people; internal causes are logged where they happen, not returned.

/// An error of this area's, by kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The request itself is wrong.
    BadRequest(String),
    /// Not signed in, or the sign-in is no longer valid.
    Unauthorized(String),
    /// Not allowed for this user.
    Forbidden(String),
    /// No such thing.
    NotFound(String),
    /// Already exists, already running, or locked by the environment.
    Conflict(String),
    /// Gone for good (an expired start, a save that was replaced).
    Gone(String),
    /// Too many at once: try again later.
    TooManyRequests(String),
    /// A service this one depends on answered badly.
    BadGateway(String),
    /// Not possible now (no worker, no port, shutting down).
    Unavailable(String),
    /// Something broke on our side.
    Internal(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest(message.into())
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::Forbidden(message.into())
    }
    /// `what` not found.
    pub fn not_found(what: &str) -> Self {
        Self::NotFound(format!("{what} not found"))
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }
    pub fn gone(message: impl Into<String>) -> Self {
        Self::Gone(message.into())
    }
    pub fn bad_gateway(message: impl Into<String>) -> Self {
        Self::BadGateway(message.into())
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::Unavailable(message.into())
    }
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::Unauthorized(message.into())
    }
    /// Not found, said in full.
    pub fn missing(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }
    pub fn too_many_requests(message: impl Into<String>) -> Self {
        Self::TooManyRequests(message.into())
    }
    /// An internal error whose message may be shown as it is.
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }
    /// An internal error: logged here, and only "internal error" said.
    pub fn internal(err: impl std::fmt::Display) -> Self {
        tracing::error!(error = %err, "internal error");
        Self::Internal("internal error".into())
    }

    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest(m)
            | Self::Unauthorized(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::Conflict(m)
            | Self::Gone(m)
            | Self::TooManyRequests(m)
            | Self::BadGateway(m)
            | Self::Unavailable(m)
            | Self::Internal(m) => m,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Error {}

impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        Self::internal(err)
    }
}

impl From<sovemu_sessions::Error> for Error {
    fn from(err: sovemu_sessions::Error) -> Self {
        Self::internal(err)
    }
}

impl From<sovemu_identity::Error> for Error {
    fn from(err: sovemu_identity::Error) -> Self {
        use sovemu_identity::Error as E;
        match err {
            E::BadRequest(m) => Self::BadRequest(m),
            E::Unauthorized(m) => Self::Unauthorized(m),
            E::Forbidden(m) => Self::Forbidden(m),
            E::NotFound(m) => Self::NotFound(m),
            E::Conflict(m) => Self::Conflict(m),
            E::TooManyRequests(m) => Self::TooManyRequests(m),
            E::Config(m) | E::Internal(m) => Self::Internal(m),
        }
    }
}

impl From<sovemu_jobs::JobError> for Error {
    fn from(e: sovemu_jobs::JobError) -> Self {
        use sovemu_jobs::JobError;
        match e {
            JobError::Running => Self::conflict(e.to_string()),
            JobError::Unavailable => Self::bad_request(e.to_string()),
            JobError::Cancelled | JobError::Failed(_) => Self::unavailable(e.to_string()),
        }
    }
}

/// What went wrong, said for the admin: a step's name and its cause, as `anyhow`'s `Context`
/// gives it. The message is shown as it is (on the Jobs page, in the log).
pub(crate) trait Context<T> {
    fn with_context<F: FnOnce() -> String>(self, message: F) -> Result<T>;
    fn context(self, message: &str) -> Result<T>;
}

impl<T, E: std::fmt::Display> Context<T> for std::result::Result<T, E> {
    fn with_context<F: FnOnce() -> String>(self, message: F) -> Result<T> {
        self.map_err(|e| Error::failed(format!("{}: {e}", message())))
    }
    fn context(self, message: &str) -> Result<T> {
        self.map_err(|e| Error::failed(format!("{message}: {e}")))
    }
}

/// Returns an internal [`Error`] whose formatted message is shown as it is.
macro_rules! bail {
    ($($arg:tt)*) => {
        return Err($crate::Error::failed(format!($($arg)*)))
    };
}
pub(crate) use bail;

impl From<sovemu_settings::Error> for Error {
    fn from(err: sovemu_settings::Error) -> Self {
        use sovemu_settings::Error as E;
        match err {
            E::BadRequest(m) => Self::BadRequest(m),
            E::Unauthorized(m) => Self::Unauthorized(m),
            E::Forbidden(m) => Self::Forbidden(m),
            E::NotFound(m) => Self::NotFound(m),
            E::Conflict(m) => Self::Conflict(m),
            E::Gone(m) => Self::Gone(m),
            E::TooManyRequests(m) => Self::TooManyRequests(m),
            E::BadGateway(m) => Self::BadGateway(m),
            E::Unavailable(m) => Self::Unavailable(m),
            E::Internal(m) => Self::Internal(m),
        }
    }
}

impl From<sovemu_catalog::Error> for Error {
    fn from(err: sovemu_catalog::Error) -> Self {
        use sovemu_catalog::Error as E;
        match err {
            E::BadRequest(m) => Self::BadRequest(m),
            E::Unauthorized(m) => Self::Unauthorized(m),
            E::Forbidden(m) => Self::Forbidden(m),
            E::NotFound(m) => Self::NotFound(m),
            E::Conflict(m) => Self::Conflict(m),
            E::Gone(m) => Self::Gone(m),
            E::TooManyRequests(m) => Self::TooManyRequests(m),
            E::BadGateway(m) => Self::BadGateway(m),
            E::Unavailable(m) => Self::Unavailable(m),
            E::Internal(m) => Self::Internal(m),
        }
    }
}

impl From<sovemu_play::Error> for Error {
    fn from(err: sovemu_play::Error) -> Self {
        use sovemu_play::Error as E;
        match err {
            E::BadRequest(m) => Self::BadRequest(m),
            E::Unauthorized(m) => Self::Unauthorized(m),
            E::Forbidden(m) => Self::Forbidden(m),
            E::NotFound(m) => Self::NotFound(m),
            E::Conflict(m) => Self::Conflict(m),
            E::Gone(m) => Self::Gone(m),
            E::TooManyRequests(m) => Self::TooManyRequests(m),
            E::BadGateway(m) => Self::BadGateway(m),
            E::Unavailable(m) => Self::Unavailable(m),
            E::Internal(m) => Self::Internal(m),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Self::failed(err.to_string())
    }
}

impl From<tokio::task::JoinError> for Error {
    fn from(err: tokio::task::JoinError) -> Self {
        Self::internal(err)
    }
}

/// A backup that cannot be written or read: said as it is (`backup.rs`).
macro_rules! failed_from {
    ($($t:ty),*) => {$(
        impl From<$t> for Error {
            fn from(err: $t) -> Self {
                Self::failed(err.to_string())
            }
        }
    )*};
}
failed_from!(zip::result::ZipError, serde_json::Error, std::path::StripPrefixError);
