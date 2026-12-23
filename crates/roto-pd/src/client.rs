//! Request–response UART client and mockable transport for Roto-PD.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};
use std::time::{Duration, Instant};

use crate::error::RotoPdError;
use crate::protocol::{
    MAX_LINE_LEN, PowerCycleOff, PowerOffDelay, PowerState, PowerStatus, RemoteError, Response,
    Telemetry, format_frame, parse_frame,
};
use crate::{DEFAULT_BAUD_RATE, DEFAULT_TIMEOUT, MAX_RETRIES};

/// Blocking line-oriented transport abstraction used by [`RotoPdClient`].
pub trait SerialTransport: BufRead + Write + Send {}

impl<T: BufRead + Write + Send> SerialTransport for T {}

/// Hardware serial port transport backed by `serialport`.
pub struct SerialPortTransport {
    reader: BufReader<Box<dyn serialport::SerialPort>>,
    writer: Box<dyn serialport::SerialPort>,
    port_path: Box<str>,
}

impl std::fmt::Debug for SerialPortTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SerialPortTransport")
            .field("port_path", &self.port_path)
            .finish_non_exhaustive()
    }
}

impl SerialPortTransport {
    /// Opens a hardware serial port configured for Roto-PD (`19200` baud, `8N1`, no flow control).
    ///
    /// # Errors
    ///
    /// Returns [`RotoPdError`] if the port cannot be opened or cloned.
    pub fn open(port_path: &str, timeout: Duration) -> Result<Self, RotoPdError> {
        let port = serialport::new(port_path, DEFAULT_BAUD_RATE)
            .data_bits(serialport::DataBits::Eight)
            .parity(serialport::Parity::None)
            .stop_bits(serialport::StopBits::One)
            .flow_control(serialport::FlowControl::None)
            .timeout(timeout)
            .open()
            .map_err(|err| RotoPdError::serial(port_path, err))?;
        let writer = port
            .try_clone()
            .map_err(|err| RotoPdError::serial(port_path, err))?;
        Ok(Self {
            reader: BufReader::new(port),
            writer,
            port_path: port_path.into(),
        })
    }

    /// Returns the configured serial device path.
    #[must_use]
    pub fn port_path(&self) -> &str {
        &self.port_path
    }
}

impl io::Read for SerialPortTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.reader.read(buf)
    }
}

impl BufRead for SerialPortTransport {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.reader.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.reader.consume(amount);
    }
}

impl Write for SerialPortTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writer.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

/// Scriptable in-memory transport for hermetic testing of [`RotoPdClient`] and CLI/UI callers.
#[derive(Debug, Default)]
pub struct MockTransport {
    incoming: VecDeque<io::Result<Vec<u8>>>,
    current: Vec<u8>,
    pos: usize,
    written: Vec<u8>,
}

impl MockTransport {
    /// Creates an empty mock transport.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues a raw line (bytes) to be returned on subsequent reads.
    pub fn push_line(&mut self, line: impl AsRef<[u8]>) {
        self.incoming.push_back(Ok(line.as_ref().to_vec()));
    }

    /// Queues a simulated read timeout error (`io::ErrorKind::TimedOut`).
    pub fn push_timeout(&mut self) {
        self.incoming.push_back(Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "simulated UART timeout",
        )));
    }

    /// Queues a simulated I/O error.
    pub fn push_error(&mut self, err: io::Error) {
        self.incoming.push_back(Err(err));
    }

    /// Returns all bytes written by the client so far as a UTF-8 lossy string.
    #[must_use]
    pub fn written_utf8(&self) -> String {
        String::from_utf8_lossy(&self.written).into_owned()
    }

    /// Returns the raw bytes written by the client so far.
    #[must_use]
    pub fn written_bytes(&self) -> &[u8] {
        &self.written
    }
}

impl io::Read for MockTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let data = self.fill_buf()?;
        if data.is_empty() {
            return Ok(0);
        }
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for MockTransport {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.pos >= self.current.len() {
            match self.incoming.pop_front() {
                Some(Ok(bytes)) => {
                    self.current = bytes;
                    self.pos = 0;
                }
                Some(Err(err)) => return Err(err),
                None => return Ok(&[]),
            }
        }
        Ok(&self.current[self.pos..])
    }

    fn consume(&mut self, amount: usize) {
        self.pos = (self.pos + amount).min(self.current.len());
    }
}

impl Write for MockTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Minimum remaining countdown time accepted during `power_off` reconciliation
/// so the host always retains headroom to complete OS shutdown.
const MIN_RECONCILE_REMAINING_MS: u32 = 5_000;

/// Allowance for clock/scheduling jitter when checking `PWR_STATUS` remaining time
/// against elapsed time since `PWR_OFF` was transmitted.
const RECONCILE_JITTER_MS: u32 = 2_000;

#[derive(Debug, Clone, Copy)]
enum ReconcileTarget {
    PowerOff { delay_s: u32 },
    PowerCycle { delay_s: u32, off_s: u32 },
}

impl ReconcileTarget {
    const fn delay_s(self) -> u32 {
        match self {
            Self::PowerOff { delay_s } | Self::PowerCycle { delay_s, .. } => delay_s,
        }
    }

    const fn allow_holding_off(self) -> bool {
        matches!(self, Self::PowerCycle { .. })
    }

    const fn is_contradictory_ack(self, resp: &Response) -> bool {
        match (self, resp) {
            (Self::PowerOff { delay_s }, Response::AckPwrOff(d)) => *d != delay_s,
            (
                Self::PowerCycle { delay_s, off_s },
                Response::AckPwrCycle {
                    delay_s: d,
                    off_s: o,
                },
            ) => *d != delay_s || *o != off_s,
            (Self::PowerOff { .. }, Response::AckPwrCycle { .. })
            | (Self::PowerCycle { .. }, Response::AckPwrOff(_)) => true,
            _ => false,
        }
    }
}

/// Reads a single ASCII line up to `max_len` bytes into `out`, enforcing `deadline`.
///
/// Returns `Ok(None)` if the line exceeded `max_len` (draining remaining bytes
/// up to the next `\n` or EOF) or contained non-ASCII bytes, preventing lossy
/// UTF-8 normalization before CRC verification.
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_len: usize,
    deadline: Instant,
) -> io::Result<Option<usize>> {
    out.clear();
    let mut total = 0usize;
    let mut invalid = false;

    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "UART line read deadline exceeded",
            ));
        }
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(if invalid { None } else { Some(total) });
        }
        let nl_pos = buf.iter().position(|&b| b == b'\n');
        let take = nl_pos.map_or(buf.len(), |i| i + 1);
        total += take;

        if !invalid {
            if total <= max_len && buf[..take].is_ascii() {
                out.extend_from_slice(&buf[..take]);
            } else {
                invalid = true;
                out.clear();
            }
        }
        reader.consume(take);

        if nl_pos.is_some() {
            return Ok(if invalid { None } else { Some(total) });
        }
    }
}

/// Request–response client for the ESP32-S3 Roto-PD power & telemetry controller.
#[derive(Debug)]
pub struct RotoPdClient<T: SerialTransport = SerialPortTransport> {
    transport: T,
    max_retries: usize,
}

impl RotoPdClient<SerialPortTransport> {
    /// Opens a Roto-PD client on the given UART device path with default `500 ms` timeout.
    ///
    /// # Errors
    ///
    /// Returns [`RotoPdError`] if the serial device cannot be opened or configured.
    pub fn open(port_path: &str) -> Result<Self, RotoPdError> {
        let transport = SerialPortTransport::open(port_path, DEFAULT_TIMEOUT)?;
        Ok(Self::with_transport(transport))
    }

    /// Returns the underlying serial device path.
    #[must_use]
    pub fn port_path(&self) -> &str {
        self.transport.port_path()
    }
}

impl<T: SerialTransport> RotoPdClient<T> {
    /// Wraps any [`SerialTransport`] (e.g., [`MockTransport`] for tests).
    #[must_use]
    pub fn with_transport(transport: T) -> Self {
        Self {
            transport,
            max_retries: MAX_RETRIES,
        }
    }

    /// Overrides the maximum retry count (clamped to `1..=MAX_RETRIES`).
    #[must_use]
    pub fn with_max_retries(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries.clamp(1, MAX_RETRIES);
        self
    }

    /// Returns a shared reference to the underlying transport.
    #[must_use]
    pub const fn transport(&self) -> &T {
        &self.transport
    }

    /// Returns a mutable reference to the underlying transport.
    pub const fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Sends a command payload and retries up to `max_retries` on timeout, EOF, or `BAD_CRC`.
    ///
    /// Kept private so external callers must use the typed methods that enforce
    /// command-specific retry and reconciliation policy.
    fn request(&mut self, payload: &str) -> Result<Response, RotoPdError> {
        self.request_attempts(payload, self.max_retries)
    }

    fn request_attempts(
        &mut self,
        payload: &str,
        attempts: usize,
    ) -> Result<Response, RotoPdError> {
        let frame = format_frame(payload);
        let mut raw_line = Vec::with_capacity(MAX_LINE_LEN);

        for _ in 0..attempts {
            self.transport.write_all(frame.as_bytes())?;
            self.transport.flush()?;
            let deadline = Instant::now() + DEFAULT_TIMEOUT;

            loop {
                if Instant::now() >= deadline {
                    break; // per-attempt deadline exceeded: retry
                }
                match read_bounded_line(&mut self.transport, &mut raw_line, MAX_LINE_LEN, deadline)
                {
                    Ok(Some(0)) => break, // EOF: retry
                    Ok(Some(_)) => {
                        if let Ok(line) = std::str::from_utf8(&raw_line)
                            && let Some(resp) = parse_frame(line)
                        {
                            if matches!(resp, Response::Err(RemoteError::BadCrc)) {
                                break; // retry
                            }
                            return Ok(resp);
                        }
                        // Discard boot noise / malformed lines and keep waiting.
                    }
                    Ok(None) => {
                        // Oversized or non-ASCII line discarded; keep waiting until deadline.
                    }
                    Err(err) if err.kind() == io::ErrorKind::TimedOut => break, // retry
                    Err(err) => return Err(RotoPdError::from(err)),
                }
            }
        }
        Err(RotoPdError::timeout())
    }

    /// Requests a single telemetry sample (`TEL_REQ`).
    ///
    /// # Errors
    ///
    /// Returns [`RotoPdError`] on I/O, timeout, remote error, or unexpected response.
    pub fn get_telemetry(&mut self) -> Result<Telemetry, RotoPdError> {
        match self.request("TEL_REQ")? {
            Response::Tel(tel) => Ok(tel),
            Response::Err(code) => Err(RotoPdError::remote(code)),
            other => Err(RotoPdError::unexpected_response(other)),
        }
    }

    /// Arms the ESP32-S3 shutdown countdown (`PWR_OFF,<delay_s>,CONFIRM`).
    ///
    /// Because `PWR_OFF` is non-idempotent, it is sent once (never blindly retried).
    /// Contradictory `ACK,PWR_OFF,<d>` replies are rejected immediately after a
    /// best-effort `PWR_ABORT`. Ambiguous timeouts, unexpected non-ACK frames, or
    /// post-transmission transport errors are reconciled via `PWR_STATUS`; if
    /// reconciliation fails, a best-effort `PWR_ABORT` is issued before returning
    /// the error so an armed countdown cannot cause an unclean 24V cut.
    ///
    /// Wait for `Ok(())` before calling `shutdown -h now`.
    ///
    /// # Errors
    ///
    /// Returns [`RotoPdError`] on I/O, timeout (when not armed), remote error (`BAD_ARG`/`BUSY`),
    /// or mismatched ack.
    pub fn power_off(&mut self, delay: PowerOffDelay) -> Result<(), RotoPdError> {
        let delay_s = delay.as_u32();
        let cmd = format!("PWR_OFF,{delay_s},CONFIRM");
        let sent_at = Instant::now();
        let target = ReconcileTarget::PowerOff { delay_s };
        match self.request_attempts(&cmd, 1) {
            Ok(Response::AckPwrOff(d)) if d == delay_s => Ok(()),
            Ok(resp @ Response::AckPwrOff(_)) => Err(self.reject_with_abort(resp)),
            Ok(Response::Err(code)) => Err(RotoPdError::remote(code)),
            Ok(other) => {
                let err = RotoPdError::unexpected_response(other);
                self.reconcile_power_cmd(target, sent_at, err)
            }
            Err(err) => self.reconcile_power_cmd(target, sent_at, err),
        }
    }

    /// Arms the ESP32-S3 hard power-cycle (`PWR_CYCLE,<delay_s>,<off_s>,CONFIRM`).
    ///
    /// Like [`Self::power_off`], `PWR_CYCLE` is non-idempotent and is sent once.
    /// Contradictory `ACK,PWR_CYCLE,<delay_s>,<off_s>` replies are rejected immediately
    /// after a best-effort `PWR_ABORT`. Ambiguous timeouts, unexpected non-ACK frames, or
    /// post-transmission transport errors are reconciled via `PWR_STATUS` (accepting
    /// `ARMED` within countdown bounds or `HOLDING_OFF` with `remaining_ms == 0`, while
    /// still rejecting contradictory late ACKs with `PWR_ABORT`); if reconciliation fails,
    /// a best-effort `PWR_ABORT` is issued before returning the error.
    ///
    /// Wait for `Ok(())` before calling `shutdown -h now`.
    ///
    /// # Errors
    ///
    /// Returns [`RotoPdError`] on I/O, timeout (when not armed), remote error (`BAD_ARG`/`BUSY`),
    /// or mismatched ack.
    pub fn power_cycle(
        &mut self,
        delay: PowerOffDelay,
        off: PowerCycleOff,
    ) -> Result<(), RotoPdError> {
        let delay_s = delay.as_u32();
        let off_s = off.as_u32();
        let cmd = format!("PWR_CYCLE,{delay_s},{off_s},CONFIRM");
        let sent_at = Instant::now();
        let target = ReconcileTarget::PowerCycle { delay_s, off_s };
        match self.request_attempts(&cmd, 1) {
            Ok(Response::AckPwrCycle {
                delay_s: d,
                off_s: o,
            }) if d == delay_s && o == off_s => Ok(()),
            Ok(resp @ Response::AckPwrCycle { .. }) => Err(self.reject_with_abort(resp)),
            Ok(Response::Err(code)) => Err(RotoPdError::remote(code)),
            Ok(other) => {
                let err = RotoPdError::unexpected_response(other);
                self.reconcile_power_cmd(target, sent_at, err)
            }
            Err(err) => self.reconcile_power_cmd(target, sent_at, err),
        }
    }

    fn reject_with_abort(&mut self, resp: Response) -> RotoPdError {
        let _ = self.power_abort();
        RotoPdError::unexpected_response(resp)
    }

    fn reconcile_power_cmd(
        &mut self,
        target: ReconcileTarget,
        sent_at: Instant,
        original_err: RotoPdError,
    ) -> Result<(), RotoPdError> {
        let max_remaining_ms = target.delay_s().saturating_mul(1_000);
        let mut final_err = original_err;
        for _ in 0..self.max_retries {
            match self.power_status() {
                Ok(status) => {
                    if target.allow_holding_off()
                        && status.state == PowerState::HoldingOff
                        && status.remaining_ms == 0
                    {
                        return Ok(());
                    }
                    let elapsed_ms =
                        u32::try_from(sent_at.elapsed().as_millis()).unwrap_or(u32::MAX);
                    let min_remaining_ms = max_remaining_ms
                        .saturating_sub(elapsed_ms.saturating_add(RECONCILE_JITTER_MS));
                    let max_plausible_remaining_ms = max_remaining_ms
                        .saturating_sub(elapsed_ms.saturating_sub(RECONCILE_JITTER_MS));
                    if status.state == PowerState::Armed
                        && status.remaining_ms >= MIN_RECONCILE_REMAINING_MS
                        && status.remaining_ms >= min_remaining_ms
                        && status.remaining_ms <= max_plausible_remaining_ms
                    {
                        return Ok(());
                    }
                    break;
                }
                // Reject contradictory late ACKs immediately; drain matching ACKs and stale frames.
                Err(retry_err) if retry_err.is_unexpected_response() => {
                    if retry_err
                        .unexpected_response_ref()
                        .is_some_and(|resp| target.is_contradictory_ack(resp))
                    {
                        final_err = retry_err;
                        break;
                    }
                }
                Err(retry_err) if retry_err.is_timeout() => break,
                Err(fatal) => {
                    final_err = fatal;
                    break;
                }
            }
        }
        // The countdown may still be armed; PWR_ABORT is idempotent.
        let _ = self.power_abort();
        Err(final_err)
    }

    /// Aborts any armed shutdown countdown (`PWR_ABORT`, idempotent).
    ///
    /// # Errors
    ///
    /// Returns [`RotoPdError`] on I/O, timeout, remote error, or unexpected response.
    pub fn power_abort(&mut self) -> Result<(), RotoPdError> {
        match self.request("PWR_ABORT")? {
            Response::AckPwrAbort => Ok(()),
            Response::Err(code) => Err(RotoPdError::remote(code)),
            other => Err(RotoPdError::unexpected_response(other)),
        }
    }

    /// Queries the current shutdown countdown state (`PWR_STATUS`).
    ///
    /// # Errors
    ///
    /// Returns [`RotoPdError`] on I/O, timeout, remote error, or unexpected response.
    pub fn power_status(&mut self) -> Result<PowerStatus, RotoPdError> {
        match self.request("PWR_STATUS")? {
            Response::PowerStatus(status) => Ok(status),
            Response::Err(code) => Err(RotoPdError::remote(code)),
            other => Err(RotoPdError::unexpected_response(other)),
        }
    }
}
