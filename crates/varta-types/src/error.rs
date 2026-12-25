//! Stable error codes and transport-independent error types for VartaDB.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Canonical error codes exposed across embedded and network boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidQuery,
    TypeError,
    UnknownField,
    AmbiguousReference,
    ConstraintViolation,
    AssertionFailed,
    ContractViolation,
    SnapshotExpired,
    NumericOverflow,
    InvalidCursor,
    Cancelled,
    NotFound,
    AlreadyExists,
    Unauthenticated,
    Forbidden,
    Conflict,
    ResourceLimit,
    DeadlineExceeded,
    StorageError,
    Corruption,
    UnknownCommit,
    UnsupportedVersion,
    UnsupportedFeature,
    Internal,
}

impl ErrorCode {
    /// Returns the canonical `SCREAMING_SNAKE_CASE` identifier (`LS17`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidQuery => "INVALID_QUERY",
            Self::TypeError => "TYPE_ERROR",
            Self::UnknownField => "UNKNOWN_FIELD",
            Self::AmbiguousReference => "AMBIGUOUS_REFERENCE",
            Self::ConstraintViolation => "CONSTRAINT_VIOLATION",
            Self::AssertionFailed => "ASSERTION_FAILED",
            Self::ContractViolation => "CONTRACT_VIOLATION",
            Self::SnapshotExpired => "SNAPSHOT_EXPIRED",
            Self::NumericOverflow => "NUMERIC_OVERFLOW",
            Self::InvalidCursor => "INVALID_CURSOR",
            Self::Cancelled => "CANCELLED",
            Self::NotFound => "NOT_FOUND",
            Self::AlreadyExists => "ALREADY_EXISTS",
            Self::Unauthenticated => "UNAUTHENTICATED",
            Self::Forbidden => "FORBIDDEN",
            Self::Conflict => "CONFLICT",
            Self::ResourceLimit => "RESOURCE_LIMIT",
            Self::DeadlineExceeded => "DEADLINE_EXCEEDED",
            Self::StorageError => "STORAGE_ERROR",
            Self::Corruption => "CORRUPTION",
            Self::UnknownCommit => "UNKNOWN_COMMIT",
            Self::UnsupportedVersion => "UNSUPPORTED_VERSION",
            Self::UnsupportedFeature => "UNSUPPORTED_FEATURE",
            Self::Internal => "INTERNAL",
        }
    }

    /// Returns the standard 5-character ISO/IEC 9075 SQLSTATE diagnostic code (`SQLC05`).
    pub const fn sqlstate(self) -> &'static str {
        match self {
            Self::InvalidQuery => "42000",
            Self::TypeError => "42804",
            Self::UnknownField => "42703",
            Self::AmbiguousReference => "42702",
            Self::ConstraintViolation => "23000",
            Self::AssertionFailed => "23514",
            Self::ContractViolation => "22000",
            Self::SnapshotExpired | Self::Conflict => "40001",
            Self::NumericOverflow => "22003",
            Self::InvalidCursor => "34000",
            Self::Cancelled | Self::DeadlineExceeded => "57014",
            Self::NotFound => "42P01",
            Self::AlreadyExists => "23505",
            Self::Unauthenticated => "28000",
            Self::Forbidden => "42501",
            Self::ResourceLimit => "53000",
            Self::StorageError => "58030",
            Self::Corruption => "XX001",
            Self::UnknownCommit => "40003",
            Self::UnsupportedVersion | Self::UnsupportedFeature => "0A000",
            Self::Internal => "XX000",
        }
    }
}

/// Transport-independent error type used across all VartaDB crates.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{code:?}: {message}")]
pub struct VartaError {
    /// Stable machine-readable error code.
    pub code: ErrorCode,
    /// Human-readable error message (must never contain secrets).
    pub message: String,
    /// Optional PostgreSQL-specific SQLSTATE refinement (e.g. `"23503"` for typed foreign key
    /// violations) preserved without changing canonical [`ErrorCode::sqlstate`] mappings.
    pub pg_sqlstate: Option<&'static str>,
}

impl VartaError {
    /// Creates a new [`VartaError`] with the given code and message.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            pg_sqlstate: None,
        }
    }

    /// Creates a typed foreign key violation mapped to PostgreSQL SQLSTATE `23503` while
    /// preserving the caller's canonical [`ErrorCode`] for backward compatibility.
    pub fn foreign_key_violation(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            pg_sqlstate: Some("23503"),
        }
    }

    /// Creates a typed CHECK constraint violation mapped to PostgreSQL SQLSTATE `23514` while
    /// preserving the caller's canonical [`ErrorCode`] for backward compatibility.
    pub fn check_violation(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            pg_sqlstate: Some("23514"),
        }
    }

    /// Returns the standard 5-character SQLSTATE code for this error (`SQLC05`).
    pub const fn sqlstate(&self) -> &'static str {
        self.code.sqlstate()
    }

    /// Returns the PostgreSQL-specific 5-character SQLSTATE code for this error, honoring
    /// typed refinements such as `23503` (`foreign_key_violation`).
    pub fn pg_sqlstate(&self) -> &'static str {
        self.pg_sqlstate.unwrap_or_else(|| self.code.sqlstate())
    }

    pub fn invalid_query(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidQuery, msg)
    }

    pub fn type_error(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::TypeError, msg)
    }

    pub fn unknown_field(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::UnknownField, msg)
    }

    pub fn ambiguous_reference(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::AmbiguousReference, msg)
    }

    pub fn constraint_violation(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::ConstraintViolation, msg)
    }

    pub fn assertion_failed(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::AssertionFailed, msg)
    }

    pub fn contract_violation(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::ContractViolation, msg)
    }

    pub fn snapshot_expired(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::SnapshotExpired, msg)
    }

    pub fn numeric_overflow(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::NumericOverflow, msg)
    }

    pub fn invalid_cursor(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidCursor, msg)
    }

    pub fn cancelled(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::Cancelled, msg)
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, msg)
    }

    pub fn already_exists(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::AlreadyExists, msg)
    }

    pub fn unauthenticated(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unauthenticated, msg)
    }

    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::Forbidden, msg)
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::Conflict, msg)
    }

    pub fn resource_limit(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::ResourceLimit, msg)
    }

    pub fn deadline_exceeded(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::DeadlineExceeded, msg)
    }

    pub fn storage_error(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::StorageError, msg)
    }

    pub fn corruption(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::Corruption, msg)
    }

    pub fn unknown_commit(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::UnknownCommit, msg)
    }

    pub fn unsupported(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::UnsupportedVersion, msg)
    }

    pub fn unsupported_feature(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::UnsupportedFeature, msg)
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, msg)
    }
}

/// Convenience result alias for VartaDB operations.
pub type Result<T> = std::result::Result<T, VartaError>;
