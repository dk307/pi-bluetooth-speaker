//! Canonical error type for the Roto-PD UART client.

use std::backtrace::Backtrace;
use std::error::Error;
use std::fmt::{self, Formatter};
use std::io;

use crate::protocol::{RemoteError, Response};

#[derive(Debug)]
pub(crate) enum RotoPdErrorKind {
    /// Underlying I/O error on the serial transport.
    Io {
        /// Original [`io::Error`].
        source: io::Error,
    },
    /// Error opening or configuring the serial port.
    Serial {
        /// Port path that failed to open.
        port: Box<str>,
        /// Original [`serialport::Error`].
        source: serialport::Error,
    },
    /// Caller-supplied argument violated a protocol constraint.
    InvalidArg {
        /// Human-readable validation message.
        message: &'static str,
    },
    /// Remote error returned by the ESP32-S3 controller.
    Remote {
        /// Firmware error code.
        code: RemoteError,
    },
    /// Well-formed response frame that did not match the issued command.
    UnexpectedResponse {
        /// Received response frame.
        response: Response,
    },
    /// Exhausted all retries without receiving a valid response.
    Timeout,
}

/// Canonical error returned by [`crate::RotoPdClient`] and protocol validators.
#[derive(Debug)]
pub struct RotoPdError {
    kind: RotoPdErrorKind,
    backtrace: Backtrace,
}

impl RotoPdError {
    fn new(kind: RotoPdErrorKind) -> Self {
        Self {
            kind,
            backtrace: Backtrace::capture(),
        }
    }

    /// Creates an invalid-argument error.
    #[must_use]
    pub fn invalid_arg(message: &'static str) -> Self {
        Self::new(RotoPdErrorKind::InvalidArg { message })
    }

    /// Creates a serial-port open/configuration error for `port`.
    #[must_use]
    pub fn serial(port: impl Into<Box<str>>, source: serialport::Error) -> Self {
        Self::new(RotoPdErrorKind::Serial {
            port: port.into(),
            source,
        })
    }

    /// Creates a remote-error wrapper from a firmware [`RemoteError`].
    #[must_use]
    pub fn remote(code: RemoteError) -> Self {
        Self::new(RotoPdErrorKind::Remote { code })
    }

    /// Creates an unexpected-response error.
    #[must_use]
    pub fn unexpected_response(response: Response) -> Self {
        Self::new(RotoPdErrorKind::UnexpectedResponse { response })
    }

    /// Creates a timeout error after exhausting retries.
    #[must_use]
    pub fn timeout() -> Self {
        Self::new(RotoPdErrorKind::Timeout)
    }

    /// Returns `true` if this error represents an underlying transport I/O error.
    #[must_use]
    pub const fn is_io(&self) -> bool {
        matches!(self.kind, RotoPdErrorKind::Io { .. })
    }

    /// Returns `true` if opening or configuring the serial port failed.
    #[must_use]
    pub const fn is_serial(&self) -> bool {
        matches!(self.kind, RotoPdErrorKind::Serial { .. })
    }

    /// Returns `true` if a caller-supplied argument violated a protocol constraint.
    #[must_use]
    pub const fn is_invalid_arg(&self) -> bool {
        matches!(self.kind, RotoPdErrorKind::InvalidArg { .. })
    }

    /// Returns `true` if the remote firmware returned an error frame.
    #[must_use]
    pub const fn is_remote(&self) -> bool {
        matches!(self.kind, RotoPdErrorKind::Remote { .. })
    }

    /// Returns `true` if the response frame did not match the issued command.
    #[must_use]
    pub const fn is_unexpected_response(&self) -> bool {
        matches!(self.kind, RotoPdErrorKind::UnexpectedResponse { .. })
    }

    pub(crate) const fn unexpected_response_ref(&self) -> Option<&Response> {
        match &self.kind {
            RotoPdErrorKind::UnexpectedResponse { response } => Some(response),
            _ => None,
        }
    }

    /// Returns `true` if this error represents a retry timeout.
    #[must_use]
    pub const fn is_timeout(&self) -> bool {
        matches!(self.kind, RotoPdErrorKind::Timeout)
    }

    /// Returns `true` if the remote firmware reported `BUSY`.
    #[must_use]
    pub const fn is_remote_busy(&self) -> bool {
        matches!(
            self.kind,
            RotoPdErrorKind::Remote {
                code: RemoteError::Busy
            }
        )
    }

    fn fmt_kind(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match &self.kind {
            RotoPdErrorKind::Io { source } => write!(f, "UART I/O error: {source}"),
            RotoPdErrorKind::Serial { port, source } => {
                write!(f, "failed to open serial port '{port}': {source}")
            }
            RotoPdErrorKind::InvalidArg { message } => write!(f, "invalid argument: {message}"),
            RotoPdErrorKind::Remote { code } => write!(f, "remote Roto-PD error: {code}"),
            RotoPdErrorKind::UnexpectedResponse { response } => {
                write!(f, "unexpected Roto-PD response: {response}")
            }
            RotoPdErrorKind::Timeout => f.write_str("timed out waiting for valid Roto-PD response"),
        }
    }
}

speaker_common::impl_canonical_error_display!(RotoPdError);

impl Error for RotoPdError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.kind {
            RotoPdErrorKind::Io { source } => Some(source),
            RotoPdErrorKind::Serial { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for RotoPdError {
    fn from(source: io::Error) -> Self {
        Self::new(RotoPdErrorKind::Io { source })
    }
}
