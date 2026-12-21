//! Request–response UART client and mockable transport for Roto-PD.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};
use std::time::Duration;

use crate::error::RotoPdError;
use crate::protocol::{
    MAX_LINE_LEN, PowerOffDelay, PowerStatus, RemoteError, Response, Telemetry, format_frame,
    parse_frame,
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

    /// Overrides the maximum retry count (clamped to at least `1`).
    #[must_use]
    pub fn with_max_retries(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries.max(1);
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
    /// # Errors
    ///
    /// Returns [`RotoPdError::Timeout`] if all retry attempts fail without a valid response,
    /// or [`RotoPdError`] (`Io`) on fatal transport errors.
    pub fn request(&mut self, payload: &str) -> Result<Response, RotoPdError> {
        let frame = format_frame(payload);
        let mut line = String::with_capacity(MAX_LINE_LEN);

        for _ in 0..self.max_retries {
            self.transport.write_all(frame.as_bytes())?;
            self.transport.flush()?;

            loop {
                line.clear();
                match self.transport.read_line(&mut line) {
                    Ok(0) => break, // EOF: retry
                    Ok(_) => {
                        if let Some(resp) = parse_frame(&line) {
                            if matches!(resp, Response::Err(RemoteError::BadCrc)) {
                                break; // retry
                            }
                            return Ok(resp);
                        }
                        // Discard boot noise / malformed lines and keep waiting.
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
    /// Wait for `Ok(())` (matching `$ACK,PWR_OFF,<delay_s>`) before calling `shutdown -h now`.
    ///
    /// # Errors
    ///
    /// Returns [`RotoPdError`] on I/O, timeout, remote error (`BAD_ARG`/`BUSY`), or mismatched ack.
    pub fn power_off(&mut self, delay: PowerOffDelay) -> Result<(), RotoPdError> {
        let delay_s = delay.as_u32();
        let cmd = format!("PWR_OFF,{delay_s},CONFIRM");
        match self.request(&cmd)? {
            Response::AckPwrOff(d) if d == delay_s => Ok(()),
            Response::Err(code) => Err(RotoPdError::remote(code)),
            other => Err(RotoPdError::unexpected_response(other)),
        }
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
