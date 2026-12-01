//! Connector-neutral categories for failed requests to remote systems.
//!
//! Every connector reports a failed remote request as one of these kinds, so
//! callers (route runs, the daemon, agents reading `--output json`) can react
//! to "the token was refused" or "the object changed meanwhile" without
//! knowing which connector or transport produced it. The message stays
//! connector-specific and never contains tokens or response bodies.

use crate::AppError;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteErrorKind {
    /// Credentials were missing or refused (401).
    Unauthorized,
    /// The account may not do this (403).
    Forbidden,
    /// No such remote object (404, 410).
    NotFound,
    /// The object changed, or exists, since it was last seen (409, 412).
    Conflict,
    /// The server runs a version or dialect the connector was not reviewed for.
    Incompatible,
    /// A response or object exceeded a configured bound (413 or a local limit).
    TooLarge,
    /// The server asked the client to slow down (429).
    RateLimited,
    /// The server failed or was unavailable (5xx), after any retries.
    Unavailable,
    /// The server answered something the connector cannot trust or parse.
    Protocol,
    /// No usable answer arrived: timeouts, refused connections, broken
    /// bodies, or a failing local tool.
    Transport,
}

impl RemoteErrorKind {
    pub const ALL: &'static [Self] = &[
        Self::Unauthorized,
        Self::Forbidden,
        Self::NotFound,
        Self::Conflict,
        Self::Incompatible,
        Self::TooLarge,
        Self::RateLimited,
        Self::Unavailable,
        Self::Protocol,
        Self::Transport,
    ];

    /// The stable `AppError` code, as reported in JSON output.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unauthorized => "remote_unauthorized",
            Self::Forbidden => "remote_forbidden",
            Self::NotFound => "remote_not_found",
            Self::Conflict => "remote_conflict",
            Self::Incompatible => "remote_incompatible",
            Self::TooLarge => "remote_too_large",
            Self::RateLimited => "remote_rate_limited",
            Self::Unavailable => "remote_unavailable",
            Self::Protocol => "remote_protocol",
            Self::Transport => "remote_transport",
        }
    }

    /// The kind of an unsuccessful HTTP status.
    #[must_use]
    pub const fn from_status(status: u16) -> Self {
        match status {
            401 => Self::Unauthorized,
            403 => Self::Forbidden,
            404 | 410 => Self::NotFound,
            409 | 412 => Self::Conflict,
            413 => Self::TooLarge,
            429 => Self::RateLimited,
            500..=599 => Self::Unavailable,
            _ => Self::Protocol,
        }
    }

    /// An error of this kind with `message`.
    #[must_use]
    pub fn error(self, message: impl std::fmt::Display) -> AppError {
        AppError::operation_with_code(self.code(), message)
    }

    /// The kind an error carries, if its code is one of these.
    #[must_use]
    pub fn of(error: &AppError) -> Option<Self> {
        let code = error.code()?;
        Self::ALL.iter().copied().find(|kind| kind.code() == code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_kinds_and_codes_round_trip() {
        assert_eq!(
            RemoteErrorKind::from_status(401),
            RemoteErrorKind::Unauthorized
        );
        assert_eq!(
            RemoteErrorKind::from_status(403),
            RemoteErrorKind::Forbidden
        );
        assert_eq!(RemoteErrorKind::from_status(410), RemoteErrorKind::NotFound);
        assert_eq!(RemoteErrorKind::from_status(412), RemoteErrorKind::Conflict);
        assert_eq!(
            RemoteErrorKind::from_status(429),
            RemoteErrorKind::RateLimited
        );
        assert_eq!(
            RemoteErrorKind::from_status(503),
            RemoteErrorKind::Unavailable
        );
        assert_eq!(RemoteErrorKind::from_status(418), RemoteErrorKind::Protocol);
        for kind in RemoteErrorKind::ALL {
            let error = kind.error("message");
            assert_eq!(RemoteErrorKind::of(&error), Some(*kind));
            assert!(kind.code().starts_with("remote_"));
        }
        assert_eq!(RemoteErrorKind::of(&AppError::operation("plain")), None);
    }
}
