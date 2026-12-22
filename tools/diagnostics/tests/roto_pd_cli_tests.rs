//! Integration and CLI tests for the `roto-pd` diagnostic utility.

use std::process::{Command, ExitCode, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use speaker_common::diag::{CliParse, NumericStats, OutputFormat};
use speaker_diagnostics::cli::roto_pd::{
    Action, CliOptions, handle_telemetry_iteration, parse_cli_args_from, print_session_summary,
    run_app,
};
use speaker_roto_pd::{MockTransport, PowerCycleOff, PowerOffDelay, RotoPdClient, format_frame};

const CLI_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(20);

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_string()).collect()
}

fn parse_opts(list: &[&str]) -> CliOptions {
    let CliParse::Options(opts) = parse_cli_args_from(args(list)).expect("expected valid options")
    else {
        panic!("expected CliParse::Options for {list:?}");
    };
    opts
}

fn run_bin_with_timeout(bin: &str, cli_args: &[&str]) -> Output {
    let mut child = Command::new(bin)
        .args(cli_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn '{bin} {cli_args:?}': {e}"));
    let deadline = Instant::now() + CLI_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child
                    .wait_with_output()
                    .unwrap_or_else(|e| panic!("failed to collect output: {e}"));
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(WAIT_POLL_INTERVAL),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("subprocess '{bin} {cli_args:?}' timed out after {CLI_PROBE_TIMEOUT:?}");
            }
            Err(e) => panic!("wait failed for '{bin} {cli_args:?}': {e}"),
        }
    }
}

#[test]
fn parse_cli_args_happy_paths() {
    let opts = parse_opts(&["-p", "/dev/ttyAMA2", "-j", "-v"]);
    assert_eq!(opts.port, "/dev/ttyAMA2");
    assert_eq!(opts.common.format, OutputFormat::Json);
    assert!(opts.common.verbose);
    assert_eq!(opts.action, Action::Telemetry);

    assert_eq!(
        parse_opts(&["--power-off", "45"]).action,
        Action::PowerOff(PowerOffDelay::new(45).unwrap())
    );
    assert_eq!(
        parse_opts(&["--power-cycle", "30", "5"]).action,
        Action::PowerCycle {
            delay: PowerOffDelay::new(30).unwrap(),
            off: PowerCycleOff::new(5).unwrap(),
        }
    );
    assert_eq!(
        parse_opts(&["--power-off-abort"]).action,
        Action::PowerAbort
    );
    assert_eq!(
        parse_opts(&["--power-off-status"]).action,
        Action::PowerStatus
    );
    assert!(matches!(
        parse_cli_args_from(args(&["--help"])),
        Ok(CliParse::Help)
    ));
    assert!(matches!(
        parse_cli_args_from(args(&["--version"])),
        Ok(CliParse::Version)
    ));
}

#[test]
fn parse_cli_args_rejects_invalid_inputs() {
    for case in [
        &["--port"][..],
        &["--port", "   "],
        &["--power-off", "9"],
        &["--power-off", "301"],
        &["--power-off", "+30"],
        &["--power-off", "abc"],
        &["--power-off", "30", "--power-off-abort"],
        &["--power-cycle"],
        &["--power-cycle", "30"],
        &["--power-cycle", "9", "5"],
        &["--power-cycle", "30", "0"],
        &["--power-cycle", "30", "301"],
        &["--power-cycle", "30", "+5"],
        &["--power-cycle", "30", "5", "--power-off", "30"],
        &["--power-off-abort", "--power-off", "30"],
        &["--power-off-status", "--power-off", "30"],
        &["--power-off-abort", "--power-off-status"],
        &["--interval", "0.5"],
        &["--unknown"],
    ] {
        let Ok(_) = parse_cli_args_from(args(case)) else {
            continue;
        };
        panic!("expected error for args {case:?}");
    }
}

#[test]
fn run_app_telemetry_human_json_error_and_summary() {
    for (cli_args, lines, expected) in [
        (
            &["-1", "-v"][..],
            vec![format_frame("TEL,330467,24160,70,1740,28")],
            ExitCode::SUCCESS,
        ),
        (
            &["-1", "-j"][..],
            vec![format_frame("TEL,1000,24000,50,1200,25")],
            ExitCode::SUCCESS,
        ),
        (&["-1", "-j"][..], vec![], ExitCode::FAILURE),
    ] {
        let mut mock = MockTransport::new();
        for line in lines {
            mock.push_line(line);
        }
        let mut client = RotoPdClient::with_transport(mock);
        assert_eq!(
            run_app(&mut client, "/dev/mock", &parse_opts(cli_args)),
            expected
        );
    }

    let mut stats = NumericStats::default();
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("TEL,1000,24000,50,1200,25"));
    let mut client = RotoPdClient::with_transport(mock);
    let opts = parse_opts(&["-1"]);
    handle_telemetry_iteration(
        &mut client,
        "/dev/mock",
        &opts,
        "2026-01-01T00:00:00Z",
        &mut stats,
    );
    handle_telemetry_iteration(
        &mut client,
        "/dev/mock",
        &opts,
        "2026-01-01T00:00:01Z",
        &mut stats,
    );
    assert_eq!((stats.total_reads(), stats.successful_reads()), (2, 1));
    print_session_summary(&stats);
}

#[test]
fn run_app_power_actions_paths() {
    for (cli_args, reply, expected) in [
        (
            &["--power-off", "30"][..],
            Some(format_frame("ACK,PWR_OFF,30")),
            ExitCode::SUCCESS,
        ),
        (
            &["--power-off", "30", "-j"][..],
            Some(format_frame("ERR,BUSY")),
            ExitCode::FAILURE,
        ),
        (
            &["--power-off", "30"][..],
            Some(format_frame("ERR,BUSY")),
            ExitCode::FAILURE,
        ),
        (
            &["--power-cycle", "30", "5"][..],
            Some("$ACK,PWR_CYCLE,30,5*55\n".to_string()),
            ExitCode::SUCCESS,
        ),
        (
            &["--power-cycle", "30", "5", "-j"][..],
            Some("$ACK,PWR_CYCLE,30,5*55\n".to_string()),
            ExitCode::SUCCESS,
        ),
        (
            &["--power-cycle", "30", "5", "-j"][..],
            Some(format_frame("ERR,BUSY")),
            ExitCode::FAILURE,
        ),
        (
            &["--power-cycle", "30", "5"][..],
            Some(format_frame("ERR,BUSY")),
            ExitCode::FAILURE,
        ),
        (
            &["--power-off-abort", "-j"][..],
            Some(format_frame("ACK,PWR_ABORT")),
            ExitCode::SUCCESS,
        ),
        (
            &["--power-off-abort"][..],
            Some(format_frame("ACK,PWR_ABORT")),
            ExitCode::SUCCESS,
        ),
        (&["--power-off-abort"][..], None, ExitCode::FAILURE),
        (
            &["--power-off-status"][..],
            Some("$PWR_STATUS,IDLE,0*0B\n".to_string()),
            ExitCode::SUCCESS,
        ),
        (
            &["--power-off-status", "-j"][..],
            Some("$PWR_STATUS,ARMED,24500*8B\n".to_string()),
            ExitCode::SUCCESS,
        ),
        (
            &["--power-off-status"][..],
            Some(format_frame("ERR,BAD_CMD")),
            ExitCode::FAILURE,
        ),
        (
            &["--power-off-status", "-j"][..],
            Some(format_frame("ERR,BAD_CMD")),
            ExitCode::FAILURE,
        ),
    ] {
        let mut mock = MockTransport::new();
        if let Some(line) = reply {
            mock.push_line(line);
        }
        let mut client = RotoPdClient::with_transport(mock);
        assert_eq!(
            run_app(&mut client, "/dev/mock", &parse_opts(cli_args)),
            expected
        );
    }
}

#[test]
fn roto_pd_binary_cli_probes() {
    let bin = env!("CARGO_BIN_EXE_roto-pd");

    let help = run_bin_with_timeout(bin, &["--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Roto-PD Power & Telemetry Controller"));

    let version = run_bin_with_timeout(bin, &["--version"]);
    assert!(version.status.success());

    let missing_port =
        run_bin_with_timeout(bin, &["--port", "/dev/nonexistent-roto-pd-tty0", "-j"]);
    assert!(!missing_port.status.success());
    assert!(String::from_utf8_lossy(&missing_port.stdout).contains("error"));

    let missing_port_human =
        run_bin_with_timeout(bin, &["--port", "/dev/nonexistent-roto-pd-tty0"]);
    assert!(!missing_port_human.status.success());
}
