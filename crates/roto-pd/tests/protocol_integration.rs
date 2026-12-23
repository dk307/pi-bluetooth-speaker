//! Integration tests for Roto-PD protocol framing, CRC-8-CCITT, and domain types.

use speaker_roto_pd::{
    MAX_LINE_LEN, PowerCycleOff, PowerOffDelay, PowerState, PowerStatus, RemoteError, Response,
    Telemetry, crc8_ccitt, format_frame, parse_frame,
};

#[test]
fn reference_frames() {
    assert_eq!(format_frame("TEL_REQ"), "$TEL_REQ*30\n");
    assert_eq!(
        format_frame("TEL,330467,24160,70,1740,28"),
        "$TEL,330467,24160,70,1740,28*AB\n"
    );
    assert_eq!(
        format_frame("PWR_OFF,30,CONFIRM"),
        "$PWR_OFF,30,CONFIRM*35\n"
    );
    assert_eq!(format_frame("ACK,PWR_OFF,30"), "$ACK,PWR_OFF,30*E7\n");
    assert_eq!(
        format_frame("PWR_CYCLE,30,5,CONFIRM"),
        "$PWR_CYCLE,30,5,CONFIRM*27\n"
    );
    assert_eq!(
        format_frame("ACK,PWR_CYCLE,30,5"),
        "$ACK,PWR_CYCLE,30,5*55\n"
    );
    assert_eq!(format_frame("PWR_ABORT"), "$PWR_ABORT*0B\n");
    assert_eq!(format_frame("ACK,PWR_ABORT"), "$ACK,PWR_ABORT*67\n");
    assert_eq!(format_frame("ERR,BAD_CRC"), "$ERR,BAD_CRC*7C\n");
    assert_eq!(format_frame("PWR_STATUS"), "$PWR_STATUS*96\n");
    assert_eq!(format_frame("PWR_STATUS,IDLE,0"), "$PWR_STATUS,IDLE,0*0B\n");
    assert_eq!(
        format_frame("PWR_STATUS,ARMED,24500"),
        "$PWR_STATUS,ARMED,24500*8B\n"
    );
    assert_eq!(
        format_frame("PWR_STATUS,HOLDING_OFF,0"),
        "$PWR_STATUS,HOLDING_OFF,0*8B\n"
    );
    assert_eq!(
        format_frame("PWR_STATUS,EXECUTED,0"),
        "$PWR_STATUS,EXECUTED,0*28\n"
    );
}

#[test]
fn parse_valid_and_noise() {
    assert_eq!(
        parse_frame("garbage$TEL,330467,24160,70,1740,28*AB\r\n"),
        Some(Response::Tel(Telemetry {
            uptime_ms: 330_467,
            vbus_mv: 24_160,
            load_ma: 70,
            pwr_mw: 1_740,
            temp_c: 28,
        }))
    );
    assert_eq!(
        parse_frame("$ACK,PWR_OFF,30*E7\n"),
        Some(Response::AckPwrOff(30))
    );
    assert_eq!(
        parse_frame("$ACK,PWR_CYCLE,30,5*55\n"),
        Some(Response::AckPwrCycle {
            delay_s: 30,
            off_s: 5,
        })
    );
    assert_eq!(
        parse_frame("$ACK,PWR_ABORT*67\n"),
        Some(Response::AckPwrAbort)
    );
    assert_eq!(
        parse_frame("$ERR,BAD_CRC*7C\n"),
        Some(Response::Err(RemoteError::BadCrc))
    );
    assert_eq!(parse_frame("$TEL_REQ*31\n"), None);
}

#[test]
fn parse_rejects_malformed_frames() {
    assert_eq!(parse_frame(""), None);
    assert_eq!(parse_frame("no dollar sign\n"), None);
    assert_eq!(parse_frame("$*00\n"), None);
    assert_eq!(parse_frame("$TEL,1,2,3,4,5_00\n"), None);
    // Lowercase hex CRC must be rejected.
    assert_eq!(parse_frame("$ACK,PWR_OFF,30*e7\n"), None);
    // Extra field in TEL payload.
    let extra = format_frame("TEL,1,2,3,4,5,6");
    assert_eq!(parse_frame(&extra), None);
    // Unknown command payload with valid CRC.
    let unknown = format_frame("HELLO,WORLD");
    assert_eq!(parse_frame(&unknown), None);
    // Oversized frame exceeding MAX_LINE_LEN.
    let oversized_payload = "A".repeat(MAX_LINE_LEN);
    let oversized = format_frame(&oversized_payload);
    assert_eq!(parse_frame(&oversized), None);
    // Oversized noise prefix before an otherwise valid frame must also be rejected.
    let noisy_oversized = format!(
        "{}{}",
        "N".repeat(MAX_LINE_LEN),
        format_frame("ACK,PWR_ABORT")
    );
    assert_eq!(parse_frame(&noisy_oversized), None);
    // Truncated TEL payload.
    let short_tel = format_frame("TEL,1,2,3,4");
    assert_eq!(parse_frame(&short_tel), None);
    // Non-numeric ACK delay.
    let bad_ack = format_frame("ACK,PWR_OFF,abc");
    assert_eq!(parse_frame(&bad_ack), None);
    // Malformed ACK,PWR_CYCLE frames (syntax/field count only; out-of-range
    // values parse as AckPwrCycle so the client rejects them with PWR_ABORT).
    for bad in [
        "ACK,PWR_CYCLE,30",
        "ACK,PWR_CYCLE,30,abc",
        "ACK,PWR_CYCLE,abc,5",
        "ACK,PWR_CYCLE,30,5,extra",
    ] {
        assert_eq!(parse_frame(&format_frame(bad)), None, "reject {bad}");
    }
    for (raw, delay_s, off_s) in [
        ("ACK,PWR_CYCLE,0,0", 0, 0),
        ("ACK,PWR_CYCLE,9,5", 9, 5),
        ("ACK,PWR_CYCLE,301,5", 301, 5),
        ("ACK,PWR_CYCLE,30,0", 30, 0),
        ("ACK,PWR_CYCLE,30,301", 30, 301),
    ] {
        assert_eq!(
            parse_frame(&format_frame(raw)),
            Some(Response::AckPwrCycle { delay_s, off_s }),
            "raw parse {raw}"
        );
    }
}

#[test]
fn parse_all_remote_error_variants() {
    for (token, expected) in [
        ("BAD_CRC", RemoteError::BadCrc),
        ("BAD_CMD", RemoteError::BadCmd),
        ("BAD_ARG", RemoteError::BadArg),
        ("BUSY", RemoteError::Busy),
        ("CUSTOM_ERR", RemoteError::Other("CUSTOM_ERR".into())),
    ] {
        let frame = format_frame(&format!("ERR,{token}"));
        let parsed = parse_frame(&frame).expect("valid ERR frame");
        assert_eq!(parsed, Response::Err(expected.clone()));
        assert_eq!(expected.as_str(), token);
        assert_eq!(expected.to_string(), token);
        assert_eq!(parsed.to_string(), format!("ERR,{token}"));
    }
}

#[test]
fn power_off_delay_validation_and_display() {
    assert_eq!(PowerOffDelay::new(10).unwrap().as_u32(), 10);
    assert_eq!(PowerOffDelay::try_from(300).unwrap().to_string(), "300s");
    let _ = PowerOffDelay::new(9).unwrap_err();
    let _ = PowerOffDelay::new(301).unwrap_err();

    assert_eq!(PowerOffDelay::parse_str(" 30 ").unwrap().as_u32(), 30);
    let _ = PowerOffDelay::parse_str("+30").unwrap_err();
    let _ = PowerOffDelay::parse_str("-30").unwrap_err();
    let _ = PowerOffDelay::parse_str("9").unwrap_err();
    let _ = PowerOffDelay::parse_str("301").unwrap_err();
    let _ = PowerOffDelay::parse_str("abc").unwrap_err();

    assert_eq!(PowerCycleOff::new(1).unwrap().as_u32(), 1);
    assert_eq!(PowerCycleOff::try_from(300).unwrap().to_string(), "300s");
    let _ = PowerCycleOff::new(0).unwrap_err();
    let _ = PowerCycleOff::new(301).unwrap_err();

    assert_eq!(PowerCycleOff::parse_str(" 5 ").unwrap().as_u32(), 5);
    let _ = PowerCycleOff::parse_str("+5").unwrap_err();
    let _ = PowerCycleOff::parse_str("-5").unwrap_err();
    let _ = PowerCycleOff::parse_str("0").unwrap_err();
    let _ = PowerCycleOff::parse_str("301").unwrap_err();
    let _ = PowerCycleOff::parse_str("abc").unwrap_err();
}

#[test]
fn response_display_and_crc_determinism() {
    let tel = Telemetry {
        uptime_ms: 1000,
        vbus_mv: 24_000,
        load_ma: 500,
        pwr_mw: 12_000,
        temp_c: 32,
    };
    assert_eq!(
        Response::Tel(tel).to_string(),
        "TEL(uptime=1000ms, vbus=24000mV, load=500mA, pwr=12000mW, temp=32C)"
    );
    assert_eq!(Response::AckPwrOff(45).to_string(), "ACK,PWR_OFF,45");
    assert_eq!(
        Response::AckPwrCycle {
            delay_s: 30,
            off_s: 5,
        }
        .to_string(),
        "ACK,PWR_CYCLE,30,5"
    );
    assert_eq!(Response::AckPwrAbort.to_string(), "ACK,PWR_ABORT");
    assert_eq!(crc8_ccitt(b""), 0x00);
    assert_eq!(crc8_ccitt(b"TEL_REQ"), 0x30);
}

#[test]
fn parse_power_status_valid_and_malformed() {
    for (frame, state, remaining_ms, display) in [
        (
            "$PWR_STATUS,IDLE,0*0B\n",
            PowerState::Idle,
            0,
            "PWR_STATUS,IDLE,0",
        ),
        (
            "$PWR_STATUS,ARMED,24500*8B\n",
            PowerState::Armed,
            24_500,
            "PWR_STATUS,ARMED,24500",
        ),
        (
            "$PWR_STATUS,HOLDING_OFF,0*8B\n",
            PowerState::HoldingOff,
            0,
            "PWR_STATUS,HOLDING_OFF,0",
        ),
        (
            "$PWR_STATUS,EXECUTED,0*28\n",
            PowerState::Executed,
            0,
            "PWR_STATUS,EXECUTED,0",
        ),
    ] {
        let parsed = parse_frame(frame).expect("valid PWR_STATUS frame");
        assert_eq!(
            parsed,
            Response::PowerStatus(PowerStatus {
                state,
                remaining_ms,
            })
        );
        assert_eq!(parsed.to_string(), display);
    }

    for invalid in [
        format_frame("PWR_STATUS,IDLE"),
        format_frame("PWR_STATUS,IDLE,1234"),
        format_frame("PWR_STATUS,HOLDING_OFF,5"),
        format_frame("PWR_STATUS,EXECUTED,5"),
        format_frame("PWR_STATUS,IDLE,0,extra"),
        format_frame("PWR_STATUS,UNKNOWN,0"),
        format_frame("PWR_STATUS,ARMED,-1"),
    ] {
        assert_eq!(parse_frame(&invalid), None, "expected reject for {invalid}");
    }
}
