//! Wire framing, CRC-8-CCITT checksums, and typed Roto-PD protocol messages.

use std::fmt::{self, Display, Formatter};

use serde::{Deserialize, Serialize};

use crate::error::RotoPdError;

/// Maximum ASCII frame length in bytes (including `$`, `*`, 2 hex CRC digits, and `\n`).
pub const MAX_LINE_LEN: usize = 128;

/// Minimum allowed shutdown countdown delay in seconds.
pub const MIN_POWER_OFF_DELAY_S: u32 = 10;

/// Maximum allowed shutdown countdown delay in seconds.
pub const MAX_POWER_OFF_DELAY_S: u32 = 300;

/// Minimum allowed hold-off duration for `PWR_CYCLE` in seconds.
pub const MIN_POWER_CYCLE_OFF_S: u32 = 1;

/// Maximum allowed hold-off duration for `PWR_CYCLE` in seconds.
pub const MAX_POWER_CYCLE_OFF_S: u32 = 300;

const _: () = {
    assert!(MIN_POWER_OFF_DELAY_S < MAX_POWER_OFF_DELAY_S);
    assert!(MIN_POWER_CYCLE_OFF_S < MAX_POWER_CYCLE_OFF_S);
    assert!(MAX_LINE_LEN >= 32);
};

fn parse_bounded_u32(s: &str, label: &str, min: u32, max: u32) -> Result<u32, String> {
    let trimmed = s.trim();
    if trimmed.starts_with(['+', '-']) {
        return Err(format!(
            "invalid {label} '{trimmed}': sign characters are not allowed"
        ));
    }
    let value = trimmed
        .parse::<u32>()
        .map_err(|err| format!("invalid {label} '{trimmed}': {err}"))?;
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "invalid {label} '{value}': must be in {min}..={max} seconds"
        ))
    }
}

/// Validated shutdown countdown delay for `PWR_OFF` / `PWR_CYCLE` (`10..=300` s).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct PowerOffDelay(u32);

impl PowerOffDelay {
    /// Minimum allowed delay (`10` s).
    pub const MIN_SECONDS: u32 = MIN_POWER_OFF_DELAY_S;

    /// Maximum allowed delay (`300` s).
    pub const MAX_SECONDS: u32 = MAX_POWER_OFF_DELAY_S;

    /// Validates that `seconds` is within `10..=300`.
    ///
    /// # Errors
    ///
    /// Returns [`RotoPdError`] (`InvalidArg`) if `seconds` is outside `10..=300`.
    pub fn new(seconds: u32) -> Result<Self, RotoPdError> {
        if (Self::MIN_SECONDS..=Self::MAX_SECONDS).contains(&seconds) {
            Ok(Self(seconds))
        } else {
            Err(RotoPdError::invalid_arg(
                "delay_s must be in 10..=300 seconds",
            ))
        }
    }

    /// Parses a user-supplied decimal string into a validated [`PowerOffDelay`].
    ///
    /// Returns a soft user-facing error string without capturing a backtrace.
    ///
    /// # Errors
    ///
    /// Returns an error message if `s` is not a valid integer in `10..=300`.
    pub fn parse_str(s: &str) -> Result<Self, String> {
        parse_bounded_u32(s, "power-off delay", Self::MIN_SECONDS, Self::MAX_SECONDS).map(Self)
    }

    /// Returns the delay in seconds.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for PowerOffDelay {
    type Error = RotoPdError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl Display for PowerOffDelay {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}s", self.0)
    }
}

/// Validated hold-off duration for `PWR_CYCLE,<delay_s>,<off_s>,CONFIRM` (`1..=300` s).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct PowerCycleOff(u32);

impl PowerCycleOff {
    /// Minimum allowed hold-off duration (`1` s).
    pub const MIN_SECONDS: u32 = MIN_POWER_CYCLE_OFF_S;

    /// Maximum allowed hold-off duration (`300` s).
    pub const MAX_SECONDS: u32 = MAX_POWER_CYCLE_OFF_S;

    /// Validates that `seconds` is within `1..=300`.
    ///
    /// # Errors
    ///
    /// Returns [`RotoPdError`] (`InvalidArg`) if `seconds` is outside `1..=300`.
    pub fn new(seconds: u32) -> Result<Self, RotoPdError> {
        if (Self::MIN_SECONDS..=Self::MAX_SECONDS).contains(&seconds) {
            Ok(Self(seconds))
        } else {
            Err(RotoPdError::invalid_arg("off_s must be in 1..=300 seconds"))
        }
    }

    /// Parses a user-supplied decimal string into a validated [`PowerCycleOff`].
    ///
    /// Returns a soft user-facing error string without capturing a backtrace.
    ///
    /// # Errors
    ///
    /// Returns an error message if `s` is not a valid integer in `1..=300`.
    pub fn parse_str(s: &str) -> Result<Self, String> {
        parse_bounded_u32(
            s,
            "power-cycle off duration",
            Self::MIN_SECONDS,
            Self::MAX_SECONDS,
        )
        .map(Self)
    }

    /// Returns the hold-off duration in seconds.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for PowerCycleOff {
    type Error = RotoPdError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl Display for PowerCycleOff {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}s", self.0)
    }
}

/// Telemetry sample returned by `$TEL,<ms>,<vbus_mV>,<load_mA>,<pwr_mW>,<temp_C>*<CRC>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Telemetry {
    /// ESP32 uptime in milliseconds.
    pub uptime_ms: u32,
    /// Input bus voltage in millivolts.
    pub vbus_mv: i32,
    /// Load current in milliamps.
    pub load_ma: i32,
    /// Load power in milliwatts.
    pub pwr_mw: i32,
    /// Controller/board temperature in degrees Celsius.
    pub temp_c: i16,
}

/// Error code returned by the ESP32-S3 in `$ERR,<CODE>*<CRC>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RemoteError {
    /// Frame CRC-8 checksum mismatch (`BAD_CRC`).
    BadCrc,
    /// Unrecognized command (`BAD_CMD`).
    BadCmd,
    /// Invalid command argument (`BAD_ARG`).
    BadArg,
    /// Controller is busy (e.g., countdown already armed) (`BUSY`).
    Busy,
    /// Unrecognized future error code from firmware.
    Other(Box<str>),
}

impl RemoteError {
    /// Parses a firmware error token into [`RemoteError`].
    #[must_use]
    pub fn parse(code: &str) -> Self {
        match code {
            "BAD_CRC" => Self::BadCrc,
            "BAD_CMD" => Self::BadCmd,
            "BAD_ARG" => Self::BadArg,
            "BUSY" => Self::Busy,
            other => Self::Other(other.into()),
        }
    }

    /// Returns the wire token string for this error code.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::BadCrc => "BAD_CRC",
            Self::BadCmd => "BAD_CMD",
            Self::BadArg => "BAD_ARG",
            Self::Busy => "BUSY",
            Self::Other(code) => code,
        }
    }
}

impl Display for RemoteError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Shutdown countdown state reported by `$PWR_STATUS,<state>,<remaining_ms>*<CRC>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PowerState {
    /// No countdown is armed (`remaining_ms` = `0`).
    Idle,
    /// Countdown is active; `remaining_ms` decreases toward `0`.
    Armed,
    /// `PWR_CYCLE` has cut VOUT and is holding power OFF for `off_s` (`remaining_ms` = `0`).
    HoldingOff,
    /// Isolation sequence completed and VOUT is latched OFF (`remaining_ms` = `0`).
    Executed,
}

impl PowerState {
    /// Parses a firmware state token (`IDLE`, `ARMED`, `HOLDING_OFF`, `EXECUTED`).
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "IDLE" => Some(Self::Idle),
            "ARMED" => Some(Self::Armed),
            "HOLDING_OFF" => Some(Self::HoldingOff),
            "EXECUTED" => Some(Self::Executed),
            _ => None,
        }
    }

    /// Returns the wire token string for this state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Armed => "ARMED",
            Self::HoldingOff => "HOLDING_OFF",
            Self::Executed => "EXECUTED",
        }
    }
}

impl Display for PowerState {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Shutdown status returned by `$PWR_STATUS,<state>,<remaining_ms>*<CRC>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerStatus {
    /// Current shutdown state machine state.
    pub state: PowerState,
    /// Remaining milliseconds until the 24V cut (`0` when `IDLE`, `HOLDING_OFF`, or `EXECUTED`).
    pub remaining_ms: u32,
}

impl Display for PowerStatus {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "PWR_STATUS,{},{}", self.state, self.remaining_ms)
    }
}

/// Decoded response frame from the ESP32-S3 Roto-PD controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    /// Telemetry reading (`$TEL,...`).
    Tel(Telemetry),
    /// Shutdown countdown acknowledged with delay in seconds (`$ACK,PWR_OFF,<delay_s>`).
    AckPwrOff(u32),
    /// Hard power-cycle acknowledged (`$ACK,PWR_CYCLE,<delay_s>,<off_s>`).
    AckPwrCycle {
        /// Countdown delay before cutting VOUT in seconds.
        delay_s: u32,
        /// Hold-off duration before restoring VOUT in seconds.
        off_s: u32,
    },
    /// Shutdown abort acknowledged (`$ACK,PWR_ABORT`).
    AckPwrAbort,
    /// Shutdown status reading (`$PWR_STATUS,<state>,<remaining_ms>`).
    PowerStatus(PowerStatus),
    /// Remote protocol or state error (`$ERR,<code>`).
    Err(RemoteError),
}

impl Display for Response {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tel(t) => write!(
                f,
                "TEL(uptime={}ms, vbus={}mV, load={}mA, pwr={}mW, temp={}C)",
                t.uptime_ms, t.vbus_mv, t.load_ma, t.pwr_mw, t.temp_c
            ),
            Self::AckPwrOff(d) => write!(f, "ACK,PWR_OFF,{d}"),
            Self::AckPwrCycle { delay_s, off_s } => {
                write!(f, "ACK,PWR_CYCLE,{delay_s},{off_s}")
            }
            Self::AckPwrAbort => f.write_str("ACK,PWR_ABORT"),
            Self::PowerStatus(s) => write!(f, "{s}"),
            Self::Err(e) => write!(f, "ERR,{e}"),
        }
    }
}

/// Computes CRC-8-CCITT / `SMBus` (`poly=0x07`, `init=0x00`, unreflected, `xorout=0x00`).
#[must_use]
pub fn crc8_ccitt(data: &[u8]) -> u8 {
    let mut crc: u8 = 0x00;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Formats a payload into a framed ASCII command/response `$<PAYLOAD>*<CRC8>\n`.
#[must_use]
pub fn format_frame(payload: &str) -> String {
    let crc = crc8_ccitt(payload.as_bytes());
    format!("${payload}*{crc:02X}\n")
}

/// Parses and CRC-validates a single ASCII line from the Roto-PD UART stream.
///
/// Discards any leading bytes before the last `$` (such as ESP32 boot noise) and
/// tolerates trailing `\r\n` or `\n`. Returns `None` if the line exceeds
/// [`MAX_LINE_LEN`], lacks uppercase `*<2-HEX>`, fails CRC-8 verification, or
/// contains an unrecognized/malformed payload.
#[must_use]
pub fn parse_frame(line: &str) -> Option<Response> {
    let payload = extract_verified_payload(line)?;
    parse_payload(payload)
}

fn extract_verified_payload(line: &str) -> Option<&str> {
    if line.len() > MAX_LINE_LEN {
        return None;
    }
    let line = line.trim_end_matches(['\r', '\n']);
    let start = line.rfind('$')?;
    let body = &line[start + 1..];
    if body.len() < 3 {
        return None;
    }

    let star = body.len() - 3;
    if body.as_bytes()[star] != b'*' {
        return None;
    }

    let payload = &body[..star];
    let hex = &body[star + 1..];
    if !hex
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
    {
        return None;
    }

    let expected = u8::from_str_radix(hex, 16).ok()?;
    (crc8_ccitt(payload.as_bytes()) == expected).then_some(payload)
}

fn parse_payload(payload: &str) -> Option<Response> {
    if payload == "ACK,PWR_ABORT" {
        return Some(Response::AckPwrAbort);
    }
    if let Some(delay) = payload.strip_prefix("ACK,PWR_OFF,") {
        return Some(Response::AckPwrOff(delay.parse().ok()?));
    }
    if let Some(rest) = payload.strip_prefix("ACK,PWR_CYCLE,") {
        let mut it = rest.split(',');
        let delay_s = it.next()?.parse().ok()?;
        let off_s = it.next()?.parse().ok()?;
        return it
            .next()
            .is_none()
            .then_some(Response::AckPwrCycle { delay_s, off_s });
    }
    if let Some(code) = payload.strip_prefix("ERR,") {
        return Some(Response::Err(RemoteError::parse(code)));
    }
    if let Some(rest) = payload.strip_prefix("PWR_STATUS,") {
        return parse_power_status(rest).map(Response::PowerStatus);
    }
    if let Some(rest) = payload.strip_prefix("TEL,") {
        return parse_telemetry(rest).map(Response::Tel);
    }
    None
}

fn parse_power_status(rest: &str) -> Option<PowerStatus> {
    let mut it = rest.split(',');
    let state = PowerState::parse(it.next()?)?;
    let remaining_ms = it.next()?.parse().ok()?;
    if it.next().is_some() || (state != PowerState::Armed && remaining_ms != 0) {
        return None;
    }
    Some(PowerStatus {
        state,
        remaining_ms,
    })
}

fn parse_telemetry(rest: &str) -> Option<Telemetry> {
    let mut it = rest.split(',');
    let tel = Telemetry {
        uptime_ms: it.next()?.parse().ok()?,
        vbus_mv: it.next()?.parse().ok()?,
        load_ma: it.next()?.parse().ok()?,
        pwr_mw: it.next()?.parse().ok()?,
        temp_c: it.next()?.parse().ok()?,
    };
    it.next().is_none().then_some(tel)
}
