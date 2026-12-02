use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// An API error: a status and a message for the client. Internal causes are logged, not sent.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "sign in first")
    }
    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "admins only")
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }
    pub fn not_found(what: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, format!("{what} not found"))
    }
    pub fn internal(err: impl std::fmt::Display) -> Self {
        tracing::error!(error = %err, "internal error");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        Self::internal(err)
    }
}

impl From<sovemu_identity::Error> for ApiError {
    fn from(err: sovemu_identity::Error) -> Self {
        Self::new(err.status(), err.message())
    }
}

impl From<sovemu_sessions::Error> for ApiError {
    fn from(err: sovemu_sessions::Error) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<sovemu_jobs::JobError> for ApiError {
    fn from(e: sovemu_jobs::JobError) -> Self {
        use sovemu_jobs::JobError;
        match e {
            JobError::Running => ApiError::conflict(e.to_string()),
            JobError::Unavailable => ApiError::bad_request(e.to_string()),
            // Only admins start jobs, and the Jobs page shows them the same message: the button
            // that ran it says why it failed too ("is the share mounted?"). The run is recorded
            // and logged where it failed.
            JobError::Cancelled | JobError::Failed(_) => {
                ApiError::new(StatusCode::SERVICE_UNAVAILABLE, e.to_string())
            }
        }
    }
}

/// An area's error (`sovemu_settings::Error` and the others: the same kinds in each) as an API
/// error with the matching status.
macro_rules! from_area {
    ($($area:ident),*) => {$(
        impl From<$area::Error> for ApiError {
            fn from(err: $area::Error) -> Self {
                use $area::Error as E;
                let status = match &err {
                    E::BadRequest(_) => StatusCode::BAD_REQUEST,
                    E::Unauthorized(_) => StatusCode::UNAUTHORIZED,
                    E::Forbidden(_) => StatusCode::FORBIDDEN,
                    E::NotFound(_) => StatusCode::NOT_FOUND,
                    E::Conflict(_) => StatusCode::CONFLICT,
                    E::Gone(_) => StatusCode::GONE,
                    E::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
                    E::BadGateway(_) => StatusCode::BAD_GATEWAY,
                    E::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
                    E::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
                };
                Self::new(status, err.message())
            }
        }
    )*};
}

from_area!(sovemu_settings);

from_area!(sovemu_catalog, sovemu_play, sovemu_ops);
