//! UTC timestamp helpers built on [`jiff`].
//!
//! All timestamps produced by this module use a fixed-width 24-character
//! RFC 3339 UTC format (`YYYY-MM-DDTHH:MM:SS.sssZ`) so that lexicographical
//! ordering in SQLite `TEXT` columns matches chronological order.

use std::str::FromStr;

use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::error::{BridgeError, BridgeResult};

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

/// Returns the fixed-width RFC 3339 UTC timestamp for midnight (`00:00:00.000Z`) of `ts`'s day.
#[must_use]
pub fn start_of_utc_day(ts: Timestamp) -> String {
    let dt = Offset::UTC.to_datetime(ts);
    format!(
        "{:04}-{:02}-{:02}T00:00:00.000Z",
        dt.year(),
        dt.month(),
        dt.day(),
    )
}

/// Returns the UTC calendar date key (`YYYY-MM-DD`) for `ts`.
#[must_use]
pub fn utc_date_key(ts: Timestamp) -> String {
    let dt = Offset::UTC.to_datetime(ts);
    format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day())
}

/// Returns a fixed-width RFC 3339 UTC timestamp `secs` seconds after `base`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `secs` overflows `i64` or the resulting
/// timestamp is out of range.
pub fn rfc3339_after_secs_from(base: Timestamp, secs: u64) -> BridgeResult<String> {
    let secs_i64 = i64::try_from(secs)
        .map_err(|_| BridgeError::InvalidInput(format!("duration seconds overflow: {secs}")))?;
    let target = base
        .checked_add(SignedDuration::from_secs(secs_i64))
        .map_err(|err| BridgeError::InvalidInput(format!("timestamp overflow: {err}")))?;
    Ok(format_timestamp(target))
}

/// Returns a fixed-width RFC 3339 UTC timestamp `secs` seconds from now.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `secs` overflows `i64` or the resulting
/// timestamp is out of range.
pub fn rfc3339_after_secs(secs: u64) -> BridgeResult<String> {
    rfc3339_after_secs_from(now_utc(), secs)
}

/// Parses an RFC 3339 timestamp string into a [`Timestamp`].
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `value` is not a valid RFC 3339 timestamp.
pub fn parse_timestamp(value: &str) -> BridgeResult<Timestamp> {
    Timestamp::from_str(value)
        .map_err(|err| BridgeError::InvalidInput(format!("invalid timestamp '{value}': {err}")))
}

/// Returns `true` when `expires_at` is at or before `now`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `expires_at` is not a valid RFC 3339 timestamp.
pub fn is_expired(expires_at: &str, now: Timestamp) -> BridgeResult<bool> {
    let expiry = parse_timestamp(expires_at)?;
    Ok(expiry <= now)
}
