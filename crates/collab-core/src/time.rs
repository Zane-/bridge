//! UTC timestamp helpers built on [`jiff`].
//!
//! All timestamps produced by this module use a fixed-width 24-character
//! RFC 3339 UTC format (`YYYY-MM-DDTHH:MM:SS.sssZ`) so that lexicographical
//! ordering in SQLite `TEXT` columns matches chronological order.

use std::str::FromStr;

use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::error::{CollabError, CollabResult};

/// Returns the current UTC timestamp.
#[must_use]
pub fn now_utc() -> Timestamp {
    Timestamp::now()
}

/// Formats a [`Timestamp`] as a fixed-width RFC 3339 UTC string (`YYYY-MM-DDTHH:MM:SS.sssZ`).
#[must_use]
pub fn format_timestamp(ts: Timestamp) -> String {
    let dt = Offset::UTC.to_datetime(ts);
    let millis = dt.subsec_nanosecond() / 1_000_000;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        millis,
    )
}

/// Returns the current UTC timestamp formatted as fixed-width RFC 3339.
#[must_use]
pub fn now_rfc3339() -> String {
    format_timestamp(now_utc())
}

/// Returns a fixed-width RFC 3339 UTC timestamp `secs` seconds after `base`.
///
/// # Errors
/// Returns [`CollabError::InvalidInput`] if `secs` overflows `i64` or the resulting
/// timestamp is out of range.
pub fn rfc3339_after_secs_from(base: Timestamp, secs: u64) -> CollabResult<String> {
    let secs_i64 = i64::try_from(secs)
        .map_err(|_| CollabError::InvalidInput(format!("duration seconds overflow: {secs}")))?;
    let target = base
        .checked_add(SignedDuration::from_secs(secs_i64))
        .map_err(|err| CollabError::InvalidInput(format!("timestamp overflow: {err}")))?;
    Ok(format_timestamp(target))
}

/// Returns a fixed-width RFC 3339 UTC timestamp `secs` seconds from now.
///
/// # Errors
/// Returns [`CollabError::InvalidInput`] if `secs` overflows `i64` or the resulting
/// timestamp is out of range.
pub fn rfc3339_after_secs(secs: u64) -> CollabResult<String> {
    rfc3339_after_secs_from(now_utc(), secs)
}

/// Parses an RFC 3339 timestamp string into a [`Timestamp`].
///
/// # Errors
/// Returns [`CollabError::InvalidInput`] if `value` is not a valid RFC 3339 timestamp.
pub fn parse_timestamp(value: &str) -> CollabResult<Timestamp> {
    Timestamp::from_str(value)
        .map_err(|err| CollabError::InvalidInput(format!("invalid timestamp '{value}': {err}")))
}

/// Returns `true` when `expires_at` is at or before `now`.
///
/// # Errors
/// Returns [`CollabError::InvalidInput`] if `expires_at` is not a valid RFC 3339 timestamp.
pub fn is_expired(expires_at: &str, now: Timestamp) -> CollabResult<bool> {
    let expiry = parse_timestamp(expires_at)?;
    Ok(expiry <= now)
}
