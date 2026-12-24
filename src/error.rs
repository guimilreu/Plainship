use std::fmt;

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

pub type Result<T, E = Error> = std::result::Result<T, E>;

const NO_DOCKER: &str = "Docker does not answer. Check if it is running on this server.";

/// Every message here is shown to the administrator, so it says what happened
/// and, when possible, what to do.
#[derive(Debug)]
pub enum Error {
    Invalid(String),
    Unauthorized(&'static str),
    Forbidden(&'static str),
    NotFound(String),
    Conflict(String),
    TooManyAttempts,
    Docker(bollard::errors::Error),
    Database(sqlx::Error),
    Internal(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::Internal(message) => f.write_str(message),
            Self::Unauthorized(message) | Self::Forbidden(message) => f.write_str(message),
            Self::TooManyAttempts => f.write_str("Too many attempts. Wait a minute and try again."),
            Self::Docker(bollard::errors::Error::DockerResponseServerError { message, .. }) => {
                write!(f, "Docker: {message}")
            }
            Self::Docker(bollard::errors::Error::RequestTimeoutError) => {
                f.write_str("Docker took too long to answer.")
            }
            Self::Docker(bollard::errors::Error::SocketNotFoundError(_)) => f.write_str(NO_DOCKER),
            Self::Docker(bollard::errors::Error::HyperLegacyError { err }) if err.is_connect() => {
                f.write_str(NO_DOCKER)
            }
            Self::Docker(err) => {
                // The first ones only say which library noticed.
                let mut cause: &dyn std::error::Error = err;
                while let Some(source) = cause.source() {
                    cause = source;
                }
                write!(f, "Docker: {cause}")
            }
            Self::Database(err) => write!(f, "Database: {err}"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    /// Whether the same thing can work later without anybody repairing it,
    /// like when Docker restarts or the disk is full for a while.
    pub fn is_temporary(&self) -> bool {
        use bollard::errors::Error as Docker;
        matches!(
            self,
            Self::Database(_)
                | Self::Docker(
                    Docker::HyperLegacyError { .. }
                        | Docker::HyperResponseError { .. }
                        | Docker::IOError { .. }
                        | Docker::SocketNotFoundError(_)
                )
        )
    }
}

impl From<bollard::errors::Error> for Error {
    fn from(err: bollard::errors::Error) -> Self {
        Self::Docker(err)
    }
}

impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err)
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::TooManyAttempts => StatusCode::TOO_MANY_REQUESTS,
            Self::Docker(_) => StatusCode::BAD_GATEWAY,
            Self::Database(_) | Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let message = match &self {
            // Database details help nobody in the browser and may describe the
            // schema, so they only go to the server's own output.
            Self::Database(_) => {
                eprintln!("error: {self}");
                "Something went wrong while saving. The details are in the Plainship logs.".into()
            }
            _ => self.to_string(),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}
