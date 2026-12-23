//! Integration tests for `RotoPdClient`, retries, timeouts, and error reporting.

use std::error::Error;
use std::io::{self, Read};

use speaker_roto_pd::{
    MAX_LINE_LEN, MockTransport, PowerCycleOff, PowerOffDelay, PowerState, PowerStatus,
    RotoPdClient, RotoPdError, Telemetry, format_frame,
};

#[test]
fn get_telemetry_discards_noise_non_ascii_and_oversized_lines() {
    let mut mock = MockTransport::new();
    mock.push_line("ESP-ROM:esp32s3-20210327\r\n");
    mock.push_line(b"$TEL,\xFF\xFE,1*00\n");
    mock.push_line(format!("{}\n", "X".repeat(MAX_LINE_LEN + 20)));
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
    assert!(err.is_io());
    assert!(err.source().is_some());
    assert!(err.summary().contains("UART unplugged"));
}

#[test]
fn power_off_happy_path_remote_busy_mismatched_ack_and_reconcile() {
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

    // Lost ACK is reconciled via PWR_STATUS (armed -> Ok(()) without blind retry).
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_line(format_frame("PWR_STATUS,ARMED,29500"));
    let mut client = RotoPdClient::with_transport(mock);
    client
        .power_off(delay)
        .expect("reconciled armed status succeeds");
    assert_eq!(
        client.transport().written_utf8(),
        "$PWR_OFF,30,CONFIRM*35\n$PWR_STATUS*96\n"
    );

    // Lost ACK when PWR_STATUS is IDLE propagates timeout.
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_line("$PWR_STATUS,IDLE,0*0B\n");
    let mut client = RotoPdClient::with_transport(mock);
    let err = client
        .power_off(delay)
        .expect_err("idle reconcile should fail");
    assert!(err.is_timeout());

    // Lost ACK with late ACK,PWR_OFF drained before PWR_STATUS,ARMED succeeds.
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_line(format_frame("ACK,PWR_OFF,30"));
    mock.push_line(format_frame("PWR_STATUS,ARMED,29000"));
    let mut client = RotoPdClient::with_transport(mock);
    client
        .power_off(delay)
        .expect("late ACK drained during reconcile should succeed");

    // Inconsistent ARMED remaining_ms (0, too short vs elapsed, or > delay_s * 1000) fails with timeout.
    for bad_status in [
        "PWR_STATUS,ARMED,0",
        "PWR_STATUS,ARMED,5000",
        "PWR_STATUS,ARMED,60000",
    ] {
        let mut mock = MockTransport::new();
        mock.push_timeout();
        mock.push_line(format_frame(bad_status));
        let mut client = RotoPdClient::with_transport(mock);
        assert!(client.power_off(delay).unwrap_err().is_timeout());
    }

    // Fatal I/O error during reconcile propagates is_io() instead of masking as timeout.
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_error(io::Error::new(io::ErrorKind::BrokenPipe, "UART unplugged"));
    let mut client = RotoPdClient::with_transport(mock);
    assert!(client.power_off(delay).unwrap_err().is_io());

    // Unexpected non-ACK frame reconciles via PWR_STATUS and succeeds if countdown matches.
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("TEL,1000,24000,50,1200,25"));
    mock.push_line(format_frame("PWR_STATUS,ARMED,29500"));
    let mut client = RotoPdClient::with_transport(mock);
    client
        .power_off(delay)
        .expect("stale non-ACK frame reconciled against armed countdown");

    // Remote BUSY.
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BUSY"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.power_off(delay).expect_err("remote BUSY");
    assert!(err.is_remote());
    assert!(err.is_remote_busy());
    assert!(err.summary().contains("BUSY"));

    // Contradictory ACK delay is rejected immediately with best-effort PWR_ABORT.
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_OFF,60"));
    mock.push_line(format_frame("ACK,PWR_ABORT"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.power_off(delay).expect_err("mismatched delay");
    assert!(err.is_unexpected_response());
    assert!(
        client
            .transport()
            .written_utf8()
            .contains("$PWR_ABORT*0B\n")
    );
}

#[test]
fn power_cycle_happy_path_remote_busy_mismatched_ack_and_reconcile() {
    let delay = PowerOffDelay::new(30).unwrap();
    let off = PowerCycleOff::new(5).unwrap();

    // Happy path.
    let mut mock = MockTransport::new();
    mock.push_line("$ACK,PWR_CYCLE,30,5*55\n");
    let mut client = RotoPdClient::with_transport(mock);
    client.power_cycle(delay, off).expect("matching ack");
    assert_eq!(
        client.transport().written_utf8(),
        "$PWR_CYCLE,30,5,CONFIRM*27\n"
    );

    // Lost ACK is reconciled via PWR_STATUS (ARMED).
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_line(format_frame("PWR_STATUS,ARMED,29500"));
    let mut client = RotoPdClient::with_transport(mock);
    client
        .power_cycle(delay, off)
        .expect("reconciled armed status succeeds");
    assert_eq!(
        client.transport().written_utf8(),
        "$PWR_CYCLE,30,5,CONFIRM*27\n$PWR_STATUS*96\n"
    );

    // Lost ACK is reconciled via PWR_STATUS (HOLDING_OFF,0).
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_line("$PWR_STATUS,HOLDING_OFF,0*8B\n");
    let mut client = RotoPdClient::with_transport(mock);
    client
        .power_cycle(delay, off)
        .expect("reconciled holding_off status succeeds");

    // Lost ACK on power_off does NOT accept HOLDING_OFF.
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_line("$PWR_STATUS,HOLDING_OFF,0*8B\n");
    let mut client = RotoPdClient::with_transport(mock);
    assert!(client.power_off(delay).unwrap_err().is_timeout());

    // Unexpected non-ACK frame reconciles via PWR_STATUS.
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("TEL,1000,24000,50,1200,25"));
    mock.push_line(format_frame("PWR_STATUS,ARMED,29500"));
    let mut client = RotoPdClient::with_transport(mock);
    client
        .power_cycle(delay, off)
        .expect("stale non-ACK frame reconciled");

    // Remote BUSY.
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BUSY"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.power_cycle(delay, off).expect_err("remote BUSY");
    assert!(err.is_remote());
    assert!(err.is_remote_busy());

    // Mismatched ACK delay, off_s, or out-of-range echo is rejected with best-effort PWR_ABORT.
    for bad_ack in [
        "ACK,PWR_CYCLE,60,5",
        "ACK,PWR_CYCLE,30,10",
        "ACK,PWR_CYCLE,30,301",
    ] {
        let mut mock = MockTransport::new();
        mock.push_line(format_frame(bad_ack));
        mock.push_line(format_frame("ACK,PWR_ABORT"));
        let mut client = RotoPdClient::with_transport(mock);
        let err = client
            .power_cycle(delay, off)
            .expect_err("mismatched power_cycle ack");
        assert!(err.is_unexpected_response());
        assert!(
            client
                .transport()
                .written_utf8()
                .contains("$PWR_ABORT*0B\n")
        );
    }
}

#[test]
fn reconcile_rejects_contradictory_late_acks_and_drains_matching() {
    let delay = PowerOffDelay::new(30).unwrap();
    let off = PowerCycleOff::new(5).unwrap();

    // Late contradictory ACK during PWR_STATUS reconciliation is rejected with PWR_ABORT.
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_line(format_frame("ACK,PWR_CYCLE,30,300"));
    mock.push_line(format_frame("PWR_STATUS,ARMED,29500"));
    mock.push_line(format_frame("ACK,PWR_ABORT"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client
        .power_cycle(delay, off)
        .expect_err("late contradictory cycle ACK must fail");
    assert!(err.is_unexpected_response());
    assert!(
        client
            .transport()
            .written_utf8()
            .contains("$PWR_ABORT*0B\n")
    );

    // Late matching ACK during PWR_STATUS reconciliation is drained and succeeds.
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_line(format_frame("ACK,PWR_CYCLE,30,5"));
    mock.push_line(format_frame("PWR_STATUS,ARMED,29000"));
    let mut client = RotoPdClient::with_transport(mock);
    client
        .power_cycle(delay, off)
        .expect("late matching cycle ACK drained during reconcile should succeed");

    // Late contradictory ACK during power_off reconciliation is also rejected with PWR_ABORT.
    let mut mock = MockTransport::new();
    mock.push_timeout();
    mock.push_line(format_frame("ACK,PWR_OFF,60"));
    mock.push_line(format_frame("PWR_STATUS,ARMED,29500"));
    mock.push_line(format_frame("ACK,PWR_ABORT"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client
        .power_off(delay)
        .expect_err("late contradictory power_off ACK must fail");
    assert!(err.is_unexpected_response());
    assert!(
        client
            .transport()
            .written_utf8()
            .contains("$PWR_ABORT*0B\n")
    );

    // Cross-command ACKs (both immediate and late during reconciliation) fail closed with PWR_ABORT.
    for (is_cycle, immediate, cross_ack) in [
        (true, false, "ACK,PWR_OFF,30"),
        (false, false, "ACK,PWR_CYCLE,30,5"),
        (true, true, "ACK,PWR_OFF,30"),
        (false, true, "ACK,PWR_CYCLE,30,5"),
    ] {
        let mut mock = MockTransport::new();
        if !immediate {
            mock.push_timeout();
        }
        mock.push_line(format_frame(cross_ack));
        if !immediate {
            mock.push_line(format_frame("PWR_STATUS,ARMED,29500"));
        }
        mock.push_line(format_frame("ACK,PWR_ABORT"));
        let mut client = RotoPdClient::with_transport(mock);
        let res = if is_cycle {
            client.power_cycle(delay, off)
        } else {
            client.power_off(delay)
        };
        assert!(res.unwrap_err().is_unexpected_response());
        assert!(
            client
                .transport()
                .written_utf8()
                .contains("$PWR_ABORT*0B\n")
        );
    }
}

#[test]
fn telemetry_abort_and_status_handle_remote_and_unexpected_responses() {
    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BAD_CMD"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.get_telemetry().expect_err("remote error");
    assert!(err.is_remote());

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_ABORT"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.get_telemetry().expect_err("unexpected response");
    assert!(err.is_unexpected_response());

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ERR,BAD_ARG"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.power_abort().expect_err("remote error");
    assert!(err.is_remote());

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_OFF,30"));
    let mut client = RotoPdClient::with_transport(mock);
    let err = client.power_abort().expect_err("unexpected response");
    assert!(err.is_unexpected_response());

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
    assert!(client.power_status().unwrap_err().is_remote());

    let mut mock = MockTransport::new();
    mock.push_line(format_frame("ACK,PWR_ABORT"));
    let mut client = RotoPdClient::with_transport(mock);
    assert!(client.power_status().unwrap_err().is_unexpected_response());
}

#[test]
fn open_nonexistent_port_returns_serial_error() {
    let err = RotoPdClient::open("/dev/nonexistent-roto-pd-tty0")
        .expect_err("missing serial port should fail");
    assert!(err.is_serial());
    assert!(err.source().is_some());
    assert!(err.summary().contains("/dev/nonexistent-roto-pd-tty0"));
}

#[test]
fn error_constructor_invalid_arg_formats_cleanly() {
    let err = RotoPdError::invalid_arg("bad delay");
    assert!(err.is_invalid_arg());
    assert!(err.summary().contains("bad delay"));
    assert!(err.source().is_none());
}

#[test]
fn mock_transport_read_and_accessors_work() {
    let mut mock = MockTransport::new();
    mock.push_line("OK\n");
    let mut buf = [0u8; 8];
    let n = mock.read(&mut buf).expect("read ok");
    assert_eq!(&buf[..n], b"OK\n");
    assert_eq!(mock.read(&mut buf).expect("eof ok"), 0);

    mock.push_line(format_frame("ACK,PWR_ABORT"));
    let mut client = RotoPdClient::with_transport(mock);
    client.power_abort().expect("abort ok");
    assert_eq!(client.transport().written_bytes(), b"$PWR_ABORT*0B\n");
    client
        .transport_mut()
        .push_line(format_frame("ACK,PWR_ABORT"));
    client.power_abort().expect("second abort ok");
}
