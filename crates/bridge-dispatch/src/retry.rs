//! Which failed turns are worth running again.

use std::io::ErrorKind;
use std::time::Duration;

use crate::driver::DriverError;

/// How long to wait before each further attempt at a failed or timed-out turn. Its length is the
/// cap on retries.
pub(crate) const DEFAULT_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_secs(30), Duration::from_secs(120)];

/// Text a CLI prints when its credentials are missing, expired or refused, with `_` and `-` as
/// spaces. Keep in step with `SIGN_IN_MARKERS` in `bridge-server`'s health watchdog, which
/// alerts on the failures this leaves alone.
const SIGN_IN_MARKERS: &[&str] = &[
    "please run /login",
    "not logged in",
    "not signed in",
    "please sign in",
    "sign in required",
    "login required",
    "authentication error",
    "authentication failed",
    "authentication required",
    "unauthenticated",
    "not authenticated",
    "reauthenticate",
    "re authenticate",
    "api error: 401",
    "401 unauthorized",
    "http 401",
    "status 401",
    "invalid api key",
    "invalid x api key",
    "invalid grant",
    "token expired",
    "token has expired",
    "token revoked",
    "token has been revoked",
    "session expired",
    "session has expired",
    "credentials expired",
    "credentials have expired",
];

/// Whether running the turn again could go better. A refused sign-in, a missing CLI or a turn the
/// configuration rules out fails the same way until somebody fixes it.
pub(crate) fn is_retryable(err: &DriverError) -> bool {
    match err {
        DriverError::TimedOut { .. } => true,
        DriverError::Precondition(_) | DriverError::Cancelled => false,
        DriverError::Io { source, .. } => !matches!(
            source.kind(),
            ErrorKind::NotFound | ErrorKind::PermissionDenied
        ),
        DriverError::NonZeroExit { stderr, .. } => {
            let text = stderr.to_ascii_lowercase().replace(['_', '-'], " ");
            // The sandbox refuses the same command every time.
            !text.contains("denied actions") && !SIGN_IN_MARKERS.iter().any(|m| text.contains(m))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exit(stderr: &str) -> DriverError {
        DriverError::NonZeroExit {
            code: Some(1),
            stderr: stderr.to_string(),
        }
    }

    fn io(kind: ErrorKind) -> DriverError {
        DriverError::Io {
            context: "spawn".to_string(),
            source: kind.into(),
        }
    }

    #[test]
    fn only_failures_that_may_pass_are_retried() {
        for err in [
            DriverError::TimedOut { timeout_secs: 60 },
            exit("API Error: 529 overloaded"),
            exit(""),
            io(ErrorKind::WouldBlock),
        ] {
            assert!(is_retryable(&err), "{err}");
        }
        for err in [
            exit("Not logged in · Please run /login"),
            exit("API Error: 401 authentication_error"),
            exit("agy turn aborted on denied_actions: rm"),
            io(ErrorKind::NotFound),
            DriverError::Precondition("no session".to_string()),
            DriverError::Cancelled,
        ] {
            assert!(!is_retryable(&err), "{err}");
        }
    }
}
