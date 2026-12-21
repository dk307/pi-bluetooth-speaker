//! Integration tests for `RotoPdClient`, retries, timeouts, and error reporting.

use std::error::Error;
use std::io;

use speaker_roto_pd::{
    MockTransport, PowerOffDelay, PowerState, PowerStatus, RemoteError, Response, RotoPdClient,
    RotoPdError, RotoPdErrorKind, Telemetry, format_frame,
};

#[test]
fn get_telemetry_discards_noise_and_returns_sample() {
    let mut mock = MockTransport::new();
    mock.push_line("ESP-ROM:esp32s3-20210327\r\n");
    mock.push_line("corrupt$TEL,1,2*FF\n");
    mock.push_line(format_frame("TEL,330467,24160,70,1740,28"));

    let mut client = RotoPdClient::with_transport(mock);
    let tel = client.get_telemetry().expect("telemetry should succeed");
    assert_eq!(
        tel,
        Telemetry {
            uptime_ms: 330_467,
            vbus_mv: 24_160,
            load_ma: 70,
            pwr_mw: 1_740,
            temp_c: 28,
        }
    );
    assert_eq!(client.transport().written_utf8(), "$TEL_REQ*30\n");
}

#[test]
fn retries_on_bad_crc_and_timeout_then_succeeds() {
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BAD_CRC"));
    mock.push_timeout();
    mock.push_line(format_frame("ACK,PWR_ABORT"));

    let mut client = RotoPdClient::with_transport(mock);
    client.power_abort().expect("should succeed on 3rd attempt");
    assert_eq!(
        client.transport().written_utf8(),
        "$PWR_ABORT*0B\n$PWR_ABORT*0B\n$PWR_ABORT*0B\n"
    );
}

#[test]
fn exhausts_retries_and_returns_timeout() {
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_timeout();
    mock.push_timeout();

    let mut client = RotoPdClient::with_transport(mock);
    let err = client.get_telemetry().expect_err("should time out");
    assert!(err.is_timeout());
    assert!(matches!(err.kind(), RotoPdErrorKind::Timeout));
    assert!(err.summary().contains("timed out"));
    assert!(err.to_string().contains("timed out"));
    assert!(err.source().is_none());
}

#[test]
fn retries_on_eof_then_times_out() {
    let mock = MockTransport::new();
    let mut client = RotoPdClient::with_transport(mock).with_max_retries(2);
    let err = client
        .power_abort()
        .expect_err("EOF should exhaust retries");
    assert!(err.is_timeout());
    assert_eq!(
        client.transport().written_utf8(),
        "$PWR_ABORT*0B\n$PWR_ABORT*0B\n"
    );
}

#[test]
fn fatal_io_error_aborts_immediately() {
    let mut mock = MockTransport::new();
    mock.push_error(io::Error::new(io::ErrorKind::BrokenPipe, "UART unplugged"));

    let mut client = RotoPdClient::with_transport(mock);
    let err = client.get_telemetry().expect_err("fatal IO error");
    assert!(!err.is_timeout());
    assert!(matches!(err.kind(), RotoPdErrorKind::Io { .. }));
    assert!(err.source().is_some());
    assert!(err.summary().contains("UART unplugged"));
}

#[test]
fn power_off_happy_path_remote_busy_and_mismatched_ack() {
    let delay = PowerOffDelay::new(30).unwrap();

    // Happy path.
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_OFF,30"));
    let mut client = RotoPdClient::with_transport(mock);
    client.power_off(delay).expect("matching ack");
    assert_eq!(
        client.transport().written_utf8(),
        "$PWR_OFF,30,CONFIRM*35\n"
    );

    // Remote BUSY.
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BUSY"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.power_off(delay).expect_err("remote BUSY");
    assert!(err.is_remote_busy());
    assert!(err.summary().contains("BUSY"));

    // Mismatched ACK delay.
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_OFF,60"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.power_off(delay).expect_err("mismatched delay");
    assert!(matches!(
        err.kind(),
        RotoPdErrorKind::UnexpectedResponse {
            response: Response::AckPwrOff(60)
        }
    ));
}

#[test]
fn telemetry_and_abort_handle_remote_and_unexpected_responses() {
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BAD_CMD"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.get_telemetry().expect_err("remote error");
    assert!(matches!(
        err.kind(),
        RotoPdErrorKind::Remote {
            code: RemoteError::BadCmd
        }
    ));

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_ABORT"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.get_telemetry().expect_err("unexpected response");
    assert!(matches!(
        err.kind(),
        RotoPdErrorKind::UnexpectedResponse { .. }
    ));

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BAD_ARG"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.power_abort().expect_err("remote error");
    assert!(matches!(
        err.kind(),
        RotoPdErrorKind::Remote {
            code: RemoteError::BadArg
        }
    ));

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_OFF,30"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.power_abort().expect_err("unexpected response");
    assert!(matches!(
        err.kind(),
        RotoPdErrorKind::UnexpectedResponse { .. }
    ));
}

#[test]
fn open_nonexistent_port_returns_serial_error() {
    let err = RotoPdClient::open("/dev/nonexistent-roto-pd-tty0")
        .expect_err("missing serial port should fail");
    assert!(matches!(err.kind(), RotoPdErrorKind::Serial { .. }));
    assert!(err.source().is_some());
    assert!(err.summary().contains("/dev/nonexistent-roto-pd-tty0"));
}

#[test]
fn error_constructor_invalid_arg_formats_cleanly() {
    let err = RotoPdError::invalid_arg("bad delay");
    assert!(err.summary().contains("bad delay"));
    assert!(err.source().is_none());
}

#[test]
fn mock_transport_accessors_work() {
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_ABORT"));
    let mut client = RotoPdClient::with_transport(mock);
    client.power_abort().expect("abort ok");
    assert_eq!(client.transport().written_bytes(), b"$PWR_ABORT*0B\n");
    client
        .transport_mut()
        .push_line(format_frame("ACK,PWR_ABORT"));
    client.power_abort().expect("second abort ok");
}

#[test]
fn power_status_happy_path_remote_and_unexpected_responses() {
    let mut mock = MockTransport::new();
    mock.push_line("$PWR_STATUS,ARMED,24500*8B\n");
    let mut client = RotoPdClient::with_transport(mock);
    let status = client.power_status().expect("power_status should succeed");
    assert_eq!(
        status,
        PowerStatus {
            state: PowerState::Armed,
            remaining_ms: 24_500,
        }
    );
    assert_eq!(client.transport().written_utf8(), "$PWR_STATUS*96\n");

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BAD_CMD"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.power_status().expect_err("remote error");
    assert!(matches!(
        err.kind(),
        RotoPdErrorKind::Remote {
            code: RemoteError::BadCmd
        }
    ));

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_ABORT"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.power_status().expect_err("unexpected response");
    assert!(matches!(
        err.kind(),
        RotoPdErrorKind::UnexpectedResponse { .. }
    ));
}
