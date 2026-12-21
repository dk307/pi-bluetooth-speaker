//! Integration and CLI tests for the `roto-pd` diagnostic utility.

use std::process::ExitCode;

use speaker_common::diag::{CliParse, OutputFormat};
use speaker_diagnostics::cli::roto_pd::{Action, parse_cli_args_from, run_app};
use speaker_roto_pd::{MockTransport, PowerOffDelay, RotoPdClient, format_frame};

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn parse_cli_args_happy_paths() {
    let CliParse::Options(opts) = parse_cli_args_from(args(&["-p", "/dev/ttyAMA2", "-j", "-v"]))
        .expect("should parse valid args")
    else {
        panic!("expected Options");
    };
    assert_eq!(opts.port, "/dev/ttyAMA2");
    assert_eq!(opts.common.format, OutputFormat::Json);
    assert!(opts.common.verbose);
    assert_eq!(opts.action, Action::Telemetry);

    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["--power-off", "45"])).expect("power-off should parse")
    else {
        panic!("expected Options");
    };
    assert_eq!(
        opts.action,
        Action::PowerOff(PowerOffDelay::new(45).unwrap())
    );

    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["--power-off-abort"])).expect("power-off-abort should parse")
    else {
        panic!("expected Options");
    };
    assert_eq!(opts.action, Action::PowerAbort);

    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["--power-off-status"])).expect("power-off-status should parse")
    else {
        panic!("expected Options");
    };
    assert_eq!(opts.action, Action::PowerStatus);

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
        &["--power-off", "abc"],
        &["--power-off", "30", "--power-off-abort"],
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
fn run_app_telemetry_human_and_json_with_mock() {
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("TEL,330467,24160,70,1740,28"));
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["-1", "-v"])).expect("valid telemetry args")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::SUCCESS);

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("TEL,1000,24000,50,1200,25"));
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["-1", "-j"])).expect("valid json args")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::SUCCESS);
}

#[test]
fn run_app_power_off_and_abort_paths() {
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_OFF,30"));
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["--power-off", "30"])).expect("valid power-off args")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::SUCCESS);

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BUSY"));
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["--power-off", "30", "-j"])).expect("valid power-off json")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::FAILURE);

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_ABORT"));
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) = parse_cli_args_from(args(&["--power-off-abort", "-j"]))
        .expect("valid power-off-abort json")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::SUCCESS);

    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_timeout();
    mock.push_timeout();
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["--power-off-abort"])).expect("valid power-off-abort human")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::FAILURE);
}

#[test]
fn run_app_summary_and_human_error_paths() {
    use speaker_common::diag::NumericStats;
    use speaker_diagnostics::cli::roto_pd::{handle_telemetry_iteration, print_session_summary};

    let mut stats = NumericStats::default();
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("TEL,1000,24000,50,1200,25"));
    mock.push_timeout();
    mock.push_timeout();
    mock.push_timeout();
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) = parse_cli_args_from(args(&["-1"])).expect("valid telemetry")
    else {
        panic!("expected Options");
    };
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
    assert_eq!(stats.total_reads(), 2);
    assert_eq!(stats.successful_reads(), 1);
    print_session_summary(&stats);

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BUSY"));
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["--power-off", "30"])).expect("valid power-off")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::FAILURE);

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_ABORT"));
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["--power-off-abort"])).expect("valid power-off-abort")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::SUCCESS);
}

#[test]
fn roto_pd_binary_cli_probes() {
    let bin = env!("CARGO_BIN_EXE_roto-pd");

    let help = std::process::Command::new(bin)
        .arg("--help")
        .output()
        .expect("spawn roto-pd --help");
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Roto-PD Power & Telemetry Controller"));

    let version = std::process::Command::new(bin)
        .arg("--version")
        .output()
        .expect("spawn roto-pd --version");
    assert!(version.status.success());

    let missing_port = std::process::Command::new(bin)
        .args(["--port", "/dev/nonexistent-roto-pd-tty0", "-j"])
        .output()
        .expect("spawn roto-pd missing port");
    assert!(!missing_port.status.success());
    assert!(String::from_utf8_lossy(&missing_port.stdout).contains("error"));

    let missing_port_human = std::process::Command::new(bin)
        .args(["--port", "/dev/nonexistent-roto-pd-tty0"])
        .output()
        .expect("spawn roto-pd missing port human");
    assert!(!missing_port_human.status.success());
}

#[test]
fn run_app_power_status_paths() {
    let mut mock = MockTransport::new();
    mock.push_line("$PWR_STATUS,IDLE,0*0B\n");
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["--power-off-status"])).expect("valid power-off-status")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::SUCCESS);

    let mut mock = MockTransport::new();
    mock.push_line("$PWR_STATUS,ARMED,24500*8B\n");
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) = parse_cli_args_from(args(&["--power-off-status", "-j"]))
        .expect("valid power-off-status json")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::SUCCESS);

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BAD_CMD"));
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["--power-off-status"])).expect("valid power-off-status")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::FAILURE);

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BAD_CMD"));
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) = parse_cli_args_from(args(&["--power-off-status", "-j"]))
        .expect("valid power-off-status json")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::FAILURE);
}

#[test]
fn run_app_telemetry_error_returns_failure() {
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_timeout();
    mock.push_timeout();
    let mut client = RotoPdClient::with_transport(mock);
    let CliParse::Options(opts) =
        parse_cli_args_from(args(&["-1", "-j"])).expect("valid telemetry json")
    else {
        panic!("expected Options");
    };
    assert_eq!(run_app(&mut client, "/dev/mock", &opts), ExitCode::FAILURE);
}
