//! Shared validation, conversion, and error-mapping helpers for `bridge-store`.

use std::collections::BTreeSet;
use std::fmt::Display;
use std::str::FromStr;

use bridge_core::{BridgeError, BridgeResult};
use rusqlite::ErrorCode;
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Wraps an arbitrary error into [`BridgeError::Storage`] with operation context.
pub(crate) fn storage_err(context: &str, err: impl Display) -> BridgeError {
    BridgeError::Storage(format!("{context}: {err}"))
}

/// Maps a [`rusqlite::Error`] into [`BridgeError::Storage`].
pub(crate) fn map_sqlite_err(context: &str, err: &rusqlite::Error) -> BridgeError {
    BridgeError::Storage(format!("{context}: {err}"))
}

/// Returns `true` when `err` represents a `SQLite` uniqueness constraint violation.
pub(crate) const fn is_unique_violation(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: ErrorCode::ConstraintViolation,
                ..
            },
            _,
        )
    )
}

/// Validates that a string field is non-empty after trimming, returning the trimmed slice.
pub(crate) fn require_non_empty<'a>(field: &str, value: &'a str) -> BridgeResult<&'a str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(format!(
            "{field} must not be empty"
        )));
    }
    Ok(trimmed)
}

/// Serializes a value as a JSON string for storage in a `SQLite` `TEXT` column.
pub(crate) fn encode_json<T: Serialize>(field: &str, value: &T) -> BridgeResult<String> {
    serde_json::to_string(value).map_err(|err| storage_err(&format!("encode {field}"), err))
}

/// Deserializes a value stored as JSON in a `SQLite` `TEXT` column.
pub(crate) fn decode_json<T: DeserializeOwned>(field: &str, raw: &str) -> BridgeResult<T> {
    serde_json::from_str(raw).map_err(|err| storage_err(&format!("decode {field}"), err))
}

/// Safely converts a `u64` input value into a `SQLite`-compatible `i64`.
pub(crate) fn u64_to_i64(field: &str, value: u64) -> BridgeResult<i64> {
    i64::try_from(value)
        .map_err(|_| BridgeError::InvalidInput(format!("{field} overflows signed 64-bit integer")))
}

/// Safely converts a non-negative `SQLite` `i64` column value into a `u64`.
pub(crate) fn i64_to_u64(field: &str, value: i64) -> BridgeResult<u64> {
    u64::try_from(value)
        .map_err(|_| BridgeError::Storage(format!("negative {field} value in database: {value}")))
}

/// Safely converts a `usize` query limit into a `SQLite`-compatible `i64`.
pub(crate) fn usize_to_i64(field: &str, value: usize) -> BridgeResult<i64> {
    i64::try_from(value)
        .map_err(|_| BridgeError::InvalidInput(format!("{field} overflows signed 64-bit integer")))
}

/// Parses a stored enum string, reporting corrupt database values as [`BridgeError::Storage`].
pub(crate) fn parse_stored_enum<T>(field: &str, raw: &str) -> BridgeResult<T>
where
    T: FromStr<Err = BridgeError>,
{
    T::from_str(raw)
        .map_err(|err| BridgeError::Storage(format!("invalid stored {field} '{raw}': {err}")))
}

/// Normalizes tags into a deduplicated, sorted, lowercase list with empty entries removed.
pub(crate) fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for tag in tags {
        let normalized = tag.trim().to_ascii_lowercase();
        if !normalized.is_empty() {
            set.insert(normalized);
        }
    }
    set.into_iter().collect()
}

/// Converts a `bool` to a `SQLite` integer (`0` or `1`).
pub(crate) const fn bool_to_i64(value: bool) -> i64 {
    if value { 1 } else { 0 }
}

/// Converts a `SQLite` integer flag (`0` = false, non-zero = true) into a `bool`.
pub(crate) const fn i64_to_bool(value: i64) -> bool {
    value != 0
}
