//! UART protocol, commands, and client for the ESP32-S3 Roto-PD power & telemetry controller.
//!
//! Matches the ESP32-S3 firmware on `PR #3` (`9da6992`):
//! - Serial link: `19200` baud, `8N1`, no flow control (use hardware PL011 `/dev/ttyAMA4`
//!   with `dtoverlay=uart4`, GPIO 8 TX / GPIO 9 RX; avoid `/dev/ttyAMA0` which conflicts with
//!   the MA12070P amp `/ENABLE` & `/MUTE` on GPIO 14/15, and avoid mini-UART `/dev/ttyS0`).
//! - Framing: `$<PAYLOAD>*<CRC8>\n` (ASCII, max 128 bytes; tolerates `\r\n`).
//! - CRC: CRC-8-CCITT / `SMBus` (`poly=0x07`, `init=0x00`, unreflected, `xorout=0x00`).
//! - Request–response only: `TEL_REQ`, `PWR_OFF,<delay_s>,CONFIRM`,
//!   `PWR_CYCLE,<delay_s>,<off_s>,CONFIRM`, `PWR_ABORT`, `PWR_STATUS`.

pub(crate) mod client;
pub(crate) mod error;
pub(crate) mod protocol;

#[doc(inline)]
pub use client::{MockTransport, RotoPdClient, SerialPortTransport, SerialTransport};

#[doc(inline)]
pub use error::RotoPdError;

#[doc(inline)]
pub use protocol::{
    MAX_LINE_LEN, PowerCycleOff, PowerOffDelay, PowerState, PowerStatus, RemoteError, Response,
    Telemetry, crc8_ccitt, format_frame, parse_frame,
};

use std::time::Duration;

/// Default hardware PL011 UART device on Raspberry Pi 4 (`dtoverlay=uart4`, GPIO 8/9).
pub const DEFAULT_UART_PORT: &str = "/dev/ttyAMA4";

/// Default UART baud rate matching ESP32-S3 Roto-PD firmware.
pub const DEFAULT_BAUD_RATE: u32 = 19_200;

/// Per-read timeout for UART request–response exchanges.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum number of request attempts on timeout, EOF, or `BAD_CRC`.
pub const MAX_RETRIES: usize = 3;

/// Minimum recommended telemetry polling interval.
pub const MIN_POLL_INTERVAL: Duration = Duration::from_secs(1);
