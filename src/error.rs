use serde::{Deserialize, Serialize};

use crate::model::{Amount, EntityId};

/// Every failure the books can report. It serializes to the same JSON in the
/// CLI, over HTTP, and back into the client SDK.
#[derive(Debug, Clone, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum Error {
    #[error("{message}")]
    Invalid { message: String },
    #[error("entity {id} does not exist")]
    NotFound { id: EntityId },
    /// A write expected a version (or head hash) that is no longer current.
    #[error("conflict: expected {expected}, current is {current}")]
    Conflict {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<EntityId>,
        expected: String,
        current: String,
    },
    #[error("transaction does not balance")]
    Unbalanced { residual: Vec<Amount> },
    #[error("{message}")]
    Internal { message: String },
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid {
            message: message.into(),
        }
    }

    pub fn internal(message: impl std::fmt::Display) -> Self {
        Self::Internal {
            message: message.to_string(),
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::internal(error)
    }
}

impl From<sqlx::migrate::MigrateError> for Error {
    fn from(error: sqlx::migrate::MigrateError) -> Self {
        Self::internal(error)
    }
}
