# Roto-PD (ESP32-S3 Power & Telemetry Controller) Rust Crate & CLI Plan

**Status:** Implemented  
**Target Platform:** Raspberry Pi 4 Model B (`aarch64-unknown-linux-gnu`) ↔ ESP32-S3 (`PR #3`, `9da6992`)  
**Scope:** Workspace library crate `crates/roto-pd` (`speaker-roto-pd`) + diagnostic CLI binary `roto-pd` in `tools/diagnostics`

---

## 1. Overview & Goals

This plan defines the Raspberry Pi 4 Rust implementation matching the ESP32-S3 Roto-PD firmware (`PR #3`, commit `9da6992`):

1. **Reusable Library Crate (`crates/roto-pd` / `speaker-roto-pd`):**
   - Implements the ASCII `$<PAYLOAD>*<CRC8>\n` UART framing, CRC-8-CCITT checksums, typed commands/responses, retry/timeout state machine, and a mockable transport/client abstraction.
   - Designed to be shared directly by both the standalone diagnostic CLI (`roto-pd`) and future `screen-manager` UI/power-management integration.
2. **Diagnostic CLI Binary (`tools/diagnostics` → `roto-pd`):**
   - Follows the same conventions as `amp-info`, `light-read`, `temp-read`, `encoder-read`, `bt-info`, and `dsp-info` (`speaker_common::diag` flags, human + NDJSON output, `NumericStats`, exit codes).
   - Supports one-shot/repeated telemetry polling (`TEL_REQ`), armed shutdown countdown (`PWR_OFF,<delay_s>,CONFIRM`), and countdown cancellation (`PWR_ABORT`).

---

## 2. Hardware & Protocol Specification

- **Serial Link:** `19200` baud, `8N1`, no flow control.
  - **Pi 4 UART:** Hardware PL011 UART4 (`/dev/ttyAMA4` via `dtoverlay=uart4`, GPIO 8 TX / GPIO 9 RX). Avoid `/dev/ttyAMA0` (GPIO 14/15 are used by MA12070P `/ENABLE` & `/MUTE` in `audio-manager`) and avoid mini-UART `/dev/ttyS0` due to VPU clock-scaling baud drift.
  - **Wiring:** ESP32 `GPIO44` (TX) → Pi 4 `GPIO9` (Pin 21, `RXD4`), ESP32 `GPIO35` (RX) ← Pi 4 `GPIO8` (Pin 24, `TXD4`), shared `GND` (dedicated signal `GND` preferred if 24V return noise causes `BAD_CRC` retries).
- **Framing:** `$<PAYLOAD>*<CRC8>\n` (ASCII, max `128` bytes; ESP32 tolerates `\r\n`).
  - **CRC:** CRC-8-CCITT / SMBus (`poly=0x07`, `init=0x00`, unreflected, `xorout=0x00`), formatted as 2 **uppercase** hex digits over the bytes strictly between `$` and `*`.
  - Bytes before `$` (e.g. boot noise) and lines missing a valid `*<2-HEX>\n` or failing CRC verification are silently discarded.
- **Commands (request–response only, no unsolicited streaming):**
  - `TEL_REQ` → `$TEL,<ms>,<vbus_mV>,<load_mA>,<pwr_mW>,<temp_C>*<CRC>\n` (all integers)
  - `PWR_OFF,<delay_s>,CONFIRM` (`delay_s` in `10..=300`) → `$ACK,PWR_OFF,<delay_s>*<CRC>\n` (or `$ERR,BAD_ARG` / `$ERR,BUSY`)
  - `PWR_ABORT` → `$ACK,PWR_ABORT*67\n` (idempotent; clears any armed countdown)
  - `PWR_STATUS` → `$PWR_STATUS,<IDLE|ARMED|EXECUTED>,<remaining_ms>*<CRC>\n` (query shutdown state and remaining ms until 24V cut)
  - Errors: `$ERR,<BAD_CRC|BAD_CMD|BAD_ARG|BUSY>*<CRC>\n`
- **Timing & Shutdown Safety:**
  - Client read timeout: `500 ms`; retry up to `3` times on timeout, EOF, or `$ERR,BAD_CRC`; poll interval `>= 1 s`.
  - Always wait for matching `$ACK,PWR_OFF,<delay_s>` before issuing OS shutdown (`sudo shutdown -h now`).
  - On countdown expiry, the ESP32 de-inits `UART1` and sets `GPIO44`/`GPIO35` high-Z before opening the 24V switch to prevent back-powering the Pi.

---

## 3. Workspace & Crate Architecture

### 3.1 New Crate: `crates/roto-pd` (`speaker-roto-pd`)

- **Dependencies:**
  - `serialport = { version = "=4.10.1", default-features = false }` — disables the default `libudev` feature so cross-compilation for `aarch64-unknown-linux-gnu` uses pure termios `ioctl`s without requiring `libudev-dev:arm64`.
  - `speaker-common = { workspace = true }` — shared `impl_canonical_error_display!` and `runtime::run_blocking` helpers.
  - `serde = { workspace = true }` — `Serialize` (and `Deserialize` where useful) on `Telemetry` and response/error DTOs for NDJSON and future UI state.
  - `tokio = { workspace = true }` — optional/lightweight async convenience wrappers via `run_blocking` for UI consumers.
- **Module Layout (`crates/roto-pd/src/`):**
  - `lib.rs`: Constants (`DEFAULT_UART_PORT = "/dev/ttyAMA4"`, `DEFAULT_BAUD_RATE = 19_200`, `DEFAULT_TIMEOUT = Duration::from_millis(500)`, `MAX_RETRIES = 3`, `MIN_POLL_INTERVAL = Duration::from_secs(1)`), module declarations, and doc-inlined public re-exports.
  - `protocol.rs`:
    - `MAX_LINE_LEN: usize = 128`
    - `PowerOffDelay` validated newtype (`10..=300` s) with `const MIN_SECONDS: u32 = 10`, `const MAX_SECONDS: u32 = 300`, `new(u32) -> Result<Self, RotoPdError>`, `parse_str(&str) -> Result<Self, String>` (soft user-facing parser for CLI, no backtrace), and `as_u32(self) -> u32`.
    - `Telemetry` struct (`uptime_ms: u32`, `vbus_mv: i32`, `load_ma: i32`, `pwr_mw: i32`, `temp_c: i16`) with `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]`.
    - `RemoteError` enum (`BadCrc`, `BadCmd`, `BadArg`, `Busy`, `Other(Box<str>)`) with `parse(&str)` and `Display`.
    - `Response` enum (`Tel(Telemetry)`, `AckPwrOff(u32)`, `AckPwrAbort`, `Err(RemoteError)`).
    - `crc8_ccitt(&[u8]) -> u8`, `format_frame(&str) -> String`, `parse_frame(&str) -> Option<Response>`.
  - `error.rs`:
    - Canonical `RotoPdError` + `RotoPdErrorKind` struct with `Backtrace` and `speaker_common::impl_canonical_error_display!(RotoPdError)` so `summary()` emits single-line errors for NDJSON/tracing while `Display` includes backtraces for `stderr`.
    - Variants: `Io`, `Serial`, `InvalidArg`, `Remote(RemoteError)`, `UnexpectedResponse(Response)`, `Timeout`, `Cancelled`.
    - Predicate helpers: `is_timeout(&self) -> bool`, `is_cancelled(&self) -> bool`, `is_remote_busy(&self) -> bool`.
  - `client.rs`:
    - `SerialTransport` trait (`BufRead + Write + Send`) implemented for a `SerialPortTransport` wrapper (`BufReader<Box<dyn serialport::SerialPort>>` + cloned writer) and for `MockTransport` (exposed for tests and `test-util`).
    - `RotoPdClient<T: SerialTransport = SerialPortTransport>`:
      - `RotoPdClient::open(port_path: &str) -> Result<Self, RotoPdError>` (configures `19_200`, `8N1`, no flow control, `500 ms` timeout).
      - `RotoPdClient::with_transport(transport: T) -> Self` (deterministic unit/integration testing without hardware).
      - `get_telemetry(&mut self) -> Result<Telemetry, RotoPdError>`
      - `power_off(&mut self, delay: PowerOffDelay) -> Result<(), RotoPdError>`
      - `power_abort(&mut self) -> Result<(), RotoPdError>`
    - `RotoPdClientMock` (or `MockTransport` scriptable queue of responses, timeouts, `BAD_CRC` retries, and boot-noise lines) so both CLI `run_app` tests and future `screen-manager` tests run hermetically on any host.

### 3.2 Engineering Standards Compliance (`AGENTS.md`)

- **No inline `#[cfg(test)]` in `src/`:** All unit and integration tests live under `crates/roto-pd/tests/` (`protocol_integration.rs`, `client_integration.rs`).
- **Mockable backend:** All protocol, retry, timeout, `BAD_CRC`, and error-mapping paths are exercised without `/dev/ttyAMA4`.
- **Coverage target:** Maintain `> 85%` (aim for `>= 90%`) line and function coverage via `cargo llvm-cov`.
- **Clippy & Rust workspace lints:** Zero warnings under `cargo clippy --workspace --all-targets -- -D warnings`.

---

## 4. Diagnostic CLI (`tools/diagnostics` → `roto-pd`)

- **Files:**
  - `tools/diagnostics/src/bin/roto-pd.rs` — thin entrypoint calling `speaker_diagnostics::cli::roto_pd::main()` (with `speaker_common::glibc_compat!()`).
  - `tools/diagnostics/src/cli/roto_pd.rs` — CLI option parsing, human/JSON formatting, `NumericStats` summary, and `run_app` testable with `RotoPdClient<MockTransport>`.
- **CLI Flags & Behavior:**
  - Shared `CommonCliOptions` (`-1`/`--once`, `-R`/`--repeat`, `-n`/`--count <N>`, `-i`/`--interval <SECS>`, `-j`/`--json`, `-v`/`--verbose`, `-V`/`--version`, `-h`/`--help`), with default interval `1.0 s` and validation rejecting intervals `< 1.0 s` per protocol safety rules.
  - `-p`, `--port <PATH>`: UART device path (default: `/dev/ttyAMA4`).
  - `--power-off <SECS>`: Send `PWR_OFF,<SECS>,CONFIRM` (`10..=300`), verify matching `$ACK,PWR_OFF,<SECS>`, and print confirmation (human or JSON). Does **not** invoke OS `shutdown` automatically.
  - `--power-off-abort`: Send `PWR_ABORT` and verify `$ACK,PWR_ABORT`.
  - `--power-off-status`: Send `PWR_STATUS` and print the current state (`IDLE` / `ARMED` / `EXECUTED`) and remaining milliseconds.
  - Default action (when none of `--power-off`, `--power-off-abort`, or `--power-off-status` is set): poll `TEL_REQ` and print timestamped telemetry (`uptime_ms`, `vbus_mV` / `V`, `load_mA` / `A`, `pwr_mW` / `W`, `temp_C`), plus `NumericStats` min/max/avg summary on exit in repeat/count mode.
- **CLI Tests (`tools/diagnostics/tests/cli_tests.rs`):**
  - Subprocess probes for `--help`, `--version`, invalid `--port` / missing argument, `--power-off` out-of-range (`9`, `301`, `abc`), `--interval 0.5` (`< 1 s`), and conflicting action flags.
  - In-process `run_app` tests using `MockTransport` for telemetry once/repeat, JSON output, `power-off` ack, `power-abort` ack, and remote/timeout errors.

---

## 5. Workspace, CI & Deployment Wiring

1. `Cargo.toml`:
   - Add `"crates/roto-pd"` to `[workspace.members]`.
   - Add `speaker-roto-pd = { path = "crates/roto-pd" }` and `serialport = { version = "=4.10.1", default-features = false }` to `[workspace.dependencies]`.
2. `tools/diagnostics/Cargo.toml`:
   - Add `[[bin]] name = "roto-pd"` (`path = "src/bin/roto-pd.rs"`).
   - Add `speaker-roto-pd = { workspace = true }` to `[dependencies]` (and `test-util` in `[dev-dependencies]` if gated).
3. `release-plz.toml`:
   - Add `"speaker-roto-pd"` to `screen-manager.changelog_include` and add `[[package]] name = "speaker-roto-pd"` with `version_group = "appliance"`.
4. `scripts/deploy_binaries.sh`:
   - Append `roto-pd` to `KNOWN_BINARIES`.
5. `.github/workflows/core-ci.yml`:
   - Add `roto-pd` to the binary architecture verification loop and `upload-artifact` path list.
6. `docs/README.md`:
   - Add a table entry linking `roto_pd_plan.md`.

---

## 6. Future UI Integration (`services/screen-manager`)

When `screen-manager` integrates Roto-PD (in a follow-up PR):
- Add `speaker-roto-pd = { workspace = true }` to `services/screen-manager/Cargo.toml`.
- Run a background polling task (`>= 1 s` interval) using `speaker_common::runtime::run_blocking` around `Arc<Mutex<RotoPdClient>>` to publish `Telemetry` snapshots (bus voltage, load current, power draw, board temperature) to the UI state.
- Implement safe UI-triggered shutdown by calling `power_off(delay)` -> waiting for `Ok(())` (`$ACK,PWR_OFF,<delay_s>`) -> invoking `systemctl poweroff` (with `power_abort()` available if shutdown is cancelled before OS poweroff).

---

## 7. Verification Gates

Before pushing:
1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo llvm-cov --workspace --target x86_64-unknown-linux-gnu --fail-under-lines 85 --fail-under-functions 85`
4. `cargo build --target aarch64-unknown-linux-gnu --release --bins`
