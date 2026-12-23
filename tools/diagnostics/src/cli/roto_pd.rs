//! Roto-PD ESP32-S3 UART power & telemetry controller CLI application logic.
//!
//! Provides CLI diagnostics and power-control commands matching the ESP32-S3
//! firmware (`PR #3`, `9da6992`) over hardware PL011 UART4 (`/dev/ttyAMA4`,
//! `19200` baud, `8N1`, no flow control).

use std::process::ExitCode;

use speaker_common::diag::{
    CliParse, CommonCliOptions, NumericStats, OutputFormat, env_args, exit_code_for_reads,
    format_timestamp, next_arg_value, parse_args_with_common, print_min_max_avg, resolve_cli_opts,
    run_poll_loop, should_print_summary,
};
use speaker_roto_pd::{
    DEFAULT_BAUD_RATE, DEFAULT_TIMEOUT, DEFAULT_UART_PORT, MAX_RETRIES, MIN_POLL_INTERVAL,
    PowerCycleOff, PowerOffDelay, RotoPdClient, RotoPdError, SerialTransport, Telemetry,
};

/// Command action to execute against the Roto-PD controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Action {
    /// Poll telemetry (`TEL_REQ`).
    #[default]
    Telemetry,
    /// Arm the shutdown countdown (`PWR_OFF,<delay_s>,CONFIRM`).
    PowerOff(PowerOffDelay),
    /// Arm a hard power-cycle (`PWR_CYCLE,<delay_s>,<off_s>,CONFIRM`).
    PowerCycle {
        /// Countdown delay before cutting VOUT.
        delay: PowerOffDelay,
        /// Hold-off duration before restoring VOUT.
        off: PowerCycleOff,
    },
    /// Abort any armed shutdown countdown (`PWR_ABORT`).
    PowerAbort,
    /// Query current shutdown countdown state (`PWR_STATUS`).
    PowerStatus,
}

/// Command-line configuration parameters for `roto-pd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOptions {
    /// Shared common CLI options (timing, formatting, count).
    pub common: CommonCliOptions,
    /// Hardware UART device path (default: `/dev/ttyAMA4`).
    pub port: String,
    /// Selected protocol action.
    pub action: Action,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            common: CommonCliOptions::with_default_interval(MIN_POLL_INTERVAL),
            port: DEFAULT_UART_PORT.to_string(),
            action: Action::Telemetry,
        }
    }
}

/// Prints CLI usage and flag documentation to stdout.
pub fn print_usage(bin_name: &str) {
    println!("Roto-PD Power & Telemetry Controller CLI");
    println!();
    println!("Usage: {bin_name} [OPTIONS]");
    println!();
    println!("Options:");
    println!("  -p, --port <PATH>              UART device path (default: {DEFAULT_UART_PORT})");
    println!("      --power-off <SECS>         Arm shutdown countdown (10..=300 seconds)");
    println!("      --power-cycle <DELAY> <OFF>");
    println!(
        "                                 Arm hard power-cycle (delay 10..=300s, off 1..=300s)"
    );
    println!("      --power-off-abort          Abort any armed shutdown countdown");
    println!("      --power-off-status         Query current shutdown countdown state");
    println!("  -1, --once                     Read telemetry once and exit (default)");
    println!("  -R, --repeat                   Poll telemetry repeatedly until Ctrl+C");
    println!("  -n, --count <COUNT>            Read telemetry COUNT times and exit");
    println!(
        "  -i, --interval <SECS>          Polling interval in seconds (default: 1.0, min: 1.0)"
    );
    println!("  -v, --verbose                  Display UART protocol settings (human format only)");
    println!("  -j, --json                     Emit newline-delimited JSON output");
    println!("  -V, --version                  Print semantic version and exit");
    println!("  -h, --help                     Display this help text");
}

fn set_action(opts: &mut CliOptions, action: Action) -> Result<bool, String> {
    if opts.action != Action::Telemetry {
        return Err(
            "conflicting options: specify only one of --power-off, --power-cycle, --power-off-abort, or --power-off-status"
                .to_string(),
        );
    }
    opts.action = action;
    Ok(true)
}

/// Parses CLI arguments from an arbitrary iterator into [`CliParse<CliOptions>`].
///
/// # Errors
///
/// Returns a descriptive error string if argument parsing, port/delay validation,
/// or polling interval validation fails.
pub fn parse_cli_args_from<I>(args: I) -> Result<CliParse<CliOptions>, String>
where
    I: IntoIterator<Item = String>,
{
    let parsed = parse_args_with_common(
        CliOptions::default(),
        args,
        |o| &mut o.common,
        |opts, arg, args| match arg {
            "-p" | "--port" => {
                let path = next_arg_value(args, "--port")?;
                if path.trim().is_empty() {
                    return Err("invalid port path: cannot be empty".to_string());
                }
                opts.port = path;
                Ok(true)
            }
            "--power-off" => {
                let delay = PowerOffDelay::parse_str(&next_arg_value(args, "--power-off")?)?;
                set_action(opts, Action::PowerOff(delay))
            }
            "--power-cycle" => {
                let delay = PowerOffDelay::parse_str(&next_arg_value(args, "--power-cycle")?)?;
                let off = PowerCycleOff::parse_str(&next_arg_value(args, "--power-cycle")?)?;
                set_action(opts, Action::PowerCycle { delay, off })
            }
            "--power-off-abort" => set_action(opts, Action::PowerAbort),
            "--power-off-status" => set_action(opts, Action::PowerStatus),
            _ => Ok(false),
        },
    )?;

    if let CliParse::Options(ref opts) = parsed
        && opts.action == Action::Telemetry
        && opts.common.interval < MIN_POLL_INTERVAL
    {
        return Err(format!(
            "invalid interval {:.3}s: Roto-PD protocol requires >= {:.1}s",
            opts.common.interval.as_secs_f64(),
            MIN_POLL_INTERVAL.as_secs_f64()
        ));
    }

    Ok(parsed)
}

/// Parses command-line arguments from [`std::env::args`].
///
/// # Errors
///
/// Returns a descriptive error string if argument parsing fails.
pub fn parse_cli_args() -> Result<CliParse<CliOptions>, String> {
    parse_cli_args_from(env_args())
}

/// Prints UART banner information to stdout.
pub fn print_header(port: &str, verbose: bool) {
    println!("==================================================");
    println!("      ROTO-PD POWER & TELEMETRY MONITOR           ");
    println!("==================================================");
    println!("UART Port : {port} ({DEFAULT_BAUD_RATE} baud, 8N1)");
    if verbose {
        println!("Protocol  : $<PAYLOAD>*<CRC8>\\n (CRC-8-CCITT poly=0x07)");
        println!(
            "Timeout   : {} ms | Max retries: {} | Min poll: {:.1} s",
            DEFAULT_TIMEOUT.as_millis(),
            MAX_RETRIES,
            MIN_POLL_INTERVAL.as_secs_f64()
        );
    }
    println!("--------------------------------------------------");
}

/// Outputs a single successful telemetry reading in NDJSON format.
pub fn output_json_telemetry(timestamp: &str, port: &str, tel: Telemetry) {
    println!(
        "{}",
        serde_json::json!({
            "timestamp": timestamp,
            "port": port,
            "uptime_ms": tel.uptime_ms,
            "vbus_mv": tel.vbus_mv,
            "load_ma": tel.load_ma,
            "pwr_mw": tel.pwr_mw,
            "temp_c": tel.temp_c,
        })
    );
}

/// Outputs a single error record in NDJSON format.
pub fn output_json_error(timestamp: &str, port: &str, err: &RotoPdError) {
    println!(
        "{}",
        serde_json::json!({
            "timestamp": timestamp,
            "port": port,
            "error": err.summary(),
        })
    );
}

/// Prints session statistics for repeated telemetry reads.
pub fn print_session_summary(stats: &NumericStats) {
    println!("\n--- Roto-PD Telemetry Session Summary ---");
    println!("Total reads : {}", stats.total_reads());
    println!("Successful  : {}", stats.successful_reads());
    if stats.total_reads() > 0 {
        println!(
            "Read errors : {} ({:.2}% error rate)",
            stats.errors(),
            stats.error_rate_percent()
        );
    }
    print_min_max_avg(stats, "Vbus", "mV", None);
}

/// Executes a single telemetry iteration, updating stats and printing output.
pub fn handle_telemetry_iteration<T: SerialTransport>(
    client: &mut RotoPdClient<T>,
    port: &str,
    opts: &CliOptions,
    timestamp: &str,
    stats: &mut NumericStats,
) {
    match client.get_telemetry() {
        Ok(tel) => {
            stats.record_success(tel.vbus_mv as f32);
            match opts.common.format {
                OutputFormat::Json => output_json_telemetry(timestamp, port, tel),
                OutputFormat::Human => {
                    println!(
                        "[{timestamp}] Vbus: {:6} mV | Load: {:5} mA | Power: {:6} mW | Temp: {:3} C | Uptime: {} ms",
                        tel.vbus_mv, tel.load_ma, tel.pwr_mw, tel.temp_c, tel.uptime_ms
                    );
                }
            }
        }
        Err(err) => {
            stats.record_error();
            match opts.common.format {
                OutputFormat::Json => output_json_error(timestamp, port, &err),
                OutputFormat::Human => eprintln!("[{timestamp}] Read error: {err}"),
            }
        }
    }
}

/// Runs the selected Roto-PD action against the provided client.
#[must_use]
pub fn run_app<T: SerialTransport>(
    client: &mut RotoPdClient<T>,
    port: &str,
    opts: &CliOptions,
) -> ExitCode {
    match opts.action {
        Action::PowerOff(delay) => run_power_off(client, port, delay, opts.common.format),
        Action::PowerCycle { delay, off } => {
            run_power_cycle(client, port, delay, off, opts.common.format)
        }
        Action::PowerAbort => run_power_abort(client, port, opts.common.format),
        Action::PowerStatus => run_power_status(client, port, opts.common.format),
        Action::Telemetry => run_telemetry(client, port, opts),
    }
}

fn emit_action_result(
    format: OutputFormat,
    port: &str,
    label: &str,
    result: Result<(serde_json::Value, String), RotoPdError>,
) -> ExitCode {
    let timestamp = format_timestamp();
    match result {
        Ok((json, human)) => {
            if format == OutputFormat::Json {
                let mut payload = json;
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("timestamp".to_string(), serde_json::json!(timestamp));
                    obj.insert("port".to_string(), serde_json::json!(port));
                }
                println!("{payload}");
            } else {
                println!("[{timestamp}] {human}");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if format == OutputFormat::Json {
                output_json_error(&timestamp, port, &err);
            } else {
                eprintln!("[{timestamp}] {label} failed: {err}");
            }
            ExitCode::FAILURE
        }
    }
}

fn armed_result(
    action: &str,
    delay_s: u32,
    off_s: Option<u32>,
    label: &str,
) -> (serde_json::Value, String) {
    let mut json = serde_json::json!({
        "action": action,
        "delay_s": delay_s,
        "ok": true,
    });
    let detail = if let Some(off) = off_s {
        if let Some(obj) = json.as_object_mut() {
            obj.insert("off_s".to_string(), serde_json::json!(off));
        }
        format!("{label} accepted: {delay_s}s countdown (hold off {off}s)")
    } else {
        format!("{label} accepted: {delay_s}s countdown")
    };
    (
        json,
        format!("{detail} — safe to run: sudo shutdown -h now"),
    )
}

fn run_power_off<T: SerialTransport>(
    client: &mut RotoPdClient<T>,
    port: &str,
    delay: PowerOffDelay,
    format: OutputFormat,
) -> ExitCode {
    let delay_s = delay.as_u32();
    let res = client
        .power_off(delay)
        .map(|()| armed_result("power_off", delay_s, None, "PWR_OFF"));
    emit_action_result(format, port, "PWR_OFF", res)
}

fn run_power_cycle<T: SerialTransport>(
    client: &mut RotoPdClient<T>,
    port: &str,
    delay: PowerOffDelay,
    off: PowerCycleOff,
    format: OutputFormat,
) -> ExitCode {
    let delay_s = delay.as_u32();
    let off_s = off.as_u32();
    let res = client
        .power_cycle(delay, off)
        .map(|()| armed_result("power_cycle", delay_s, Some(off_s), "PWR_CYCLE"));
    emit_action_result(format, port, "PWR_CYCLE", res)
}

fn run_power_abort<T: SerialTransport>(
    client: &mut RotoPdClient<T>,
    port: &str,
    format: OutputFormat,
) -> ExitCode {
    let res = client.power_abort().map(|()| {
        (
            serde_json::json!({
                "action": "power_abort",
                "ok": true,
            }),
            "ACK,PWR_ABORT — shutdown countdown cleared".to_string(),
        )
    });
    emit_action_result(format, port, "PWR_ABORT", res)
}

fn run_power_status<T: SerialTransport>(
    client: &mut RotoPdClient<T>,
    port: &str,
    format: OutputFormat,
) -> ExitCode {
    let res = client.power_status().map(|status| {
        (
            serde_json::json!({
                "action": "power_status",
                "state": status.state,
                "remaining_ms": status.remaining_ms,
            }),
            format!(
                "State: {} | Remaining: {} ms",
                status.state, status.remaining_ms
            ),
        )
    });
    emit_action_result(format, port, "PWR_STATUS", res)
}

fn run_telemetry<T: SerialTransport>(
    client: &mut RotoPdClient<T>,
    port: &str,
    opts: &CliOptions,
) -> ExitCode {
    if opts.common.format == OutputFormat::Human {
        print_header(port, opts.common.verbose);
        if opts.common.max_count.is_none() {
            println!("Press Ctrl+C to stop monitoring.\n");
        } else {
            println!();
        }
    }

    let mut stats = NumericStats::default();
    run_poll_loop(opts.common.interval, |timestamp| {
        handle_telemetry_iteration(client, port, opts, timestamp, &mut stats);
        opts.common
            .max_count
            .is_some_and(|m| stats.total_reads() >= m)
    });

    if should_print_summary(
        opts.common.format,
        opts.common.max_count,
        stats.total_reads(),
    ) {
        print_session_summary(&stats);
    }

    exit_code_for_reads(stats.total_reads(), stats.successful_reads())
}

/// Standalone CLI binary entrypoint for `roto-pd`.
#[must_use]
pub fn main() -> ExitCode {
    let opts = match resolve_cli_opts(parse_cli_args(), "roto-pd", print_usage) {
        Ok(o) => o,
        Err(code) => return code,
    };

    let mut client = match RotoPdClient::open(&opts.port) {
        Ok(c) => c,
        Err(err) => {
            if opts.common.format == OutputFormat::Json {
                output_json_error(&format_timestamp(), &opts.port, &err);
            } else {
                eprintln!("Failed to open Roto-PD serial port '{}': {err}", opts.port);
            }
            return ExitCode::FAILURE;
        }
    };

    run_app(&mut client, &opts.port, &opts)
}
