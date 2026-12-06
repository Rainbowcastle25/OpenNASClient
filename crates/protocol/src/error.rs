use std::{error::Error, fmt, io};

use opennas_core::ErrorKind;
use reqwest::StatusCode;
use rustls::{CertificateError, Error as TlsError};

/// An application-owned message safe to show or persist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SanitizedString(&'static str);

impl SanitizedString {
    pub fn as_str(self) -> &'static str {
        self.0
    }
}

impl fmt::Display for SanitizedString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct TransportError {
    pub kind: ErrorKind,
    pub status: Option<u16>,
    pub message: SanitizedString,
}

impl TransportError {
    pub(crate) fn new(kind: ErrorKind, message: &'static str) -> Self {
        Self {
            kind,
            status: None,
            message: SanitizedString(message),
        }
    }

    /// Use for stream-source failures so callers can report them without including local paths.
    pub fn source_read() -> Self {
        Self::new(ErrorKind::Permanent, "Could not read the upload source")
    }

    pub(crate) fn invalid_href() -> Self {
        Self::new(ErrorKind::InvalidInput, "Invalid WebDAV resource href")
    }

    pub(crate) fn malformed() -> Self {
        Self::new(ErrorKind::Permanent, "Invalid WebDAV multistatus response")
    }

    pub(crate) fn status(status: StatusCode) -> Self {
        let kind = ErrorKind::from_http_status(status.as_u16());
        let message = match kind {
            ErrorKind::AuthRequired => "WebDAV authentication required",
            ErrorKind::Forbidden => "WebDAV access forbidden",
            ErrorKind::StorageFull => "WebDAV server storage is full",
            ErrorKind::Conflict => "WebDAV resource conflict",
            _ if status.is_redirection() => "WebDAV server returned a redirect",
            _ if status == StatusCode::NOT_FOUND => "WebDAV resource not found",
            _ => "Unexpected WebDAV HTTP status",
        };
        Self {
            kind,
            status: Some(status.as_u16()),
            message: SanitizedString(message),
        }
    }

    pub(crate) fn request(error: reqwest::Error) -> Self {
        if let Some(status) = error.status() {
            return Self::status(status);
        }
        let mut current: &(dyn Error + 'static) = &error;
        loop {
            if let Some(error) = current.downcast_ref::<Self>() {
                return error.clone();
            }
            if let Some(tls) = current.downcast_ref::<TlsError>() {
                let message = match tls {
                    TlsError::InvalidCertificate(
                        CertificateError::ApplicationVerificationFailure,
                    ) => "WebDAV server certificate changed",
                    _ => "WebDAV TLS validation failed",
                };
                return Self::new(ErrorKind::Permanent, message);
            }
            // std::io::Error::source delegates to the inner error's source.
            let source = if let Some(io_error) = current.downcast_ref::<io::Error>() {
                io_error
                    .get_ref()
                    .map(|inner| inner as &(dyn Error + 'static))
            } else {
                current.source()
            };
            let Some(source) = source else { break };
            current = source;
        }
        if error.is_builder() {
            Self::new(
                ErrorKind::InvalidInput,
                "Could not build the WebDAV request",
            )
        } else if error.is_timeout() {
            Self::new(ErrorKind::Transient, "WebDAV request timed out")
        } else {
            Self::new(ErrorKind::Transient, "WebDAV network or transfer failed")
        }
    }
}
