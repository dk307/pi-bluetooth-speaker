//! Integration tests for `speaker_hostname` hostname derivation and D-Bus orchestration.

use std::error::Error as _;

use speaker_bluetooth::BluetoothDevice;
use speaker_hostname::{
    DEFAULT_STATIC_HOSTNAME, DeviceName, MAX_DEVICE_NAME_LEN, MAX_STATIC_HOSTNAME_LEN,
    StaticHostname, SystemError, SystemSetup,
};

#[test]
fn device_name_validation_enforces_bounds_and_control_chars() {
    assert!(DeviceName::parse("").unwrap_err().is_invalid_input());
    assert!(
        DeviceName::parse("   \t\n ")
            .unwrap_err()
            .is_invalid_input()
    );
    assert!(
        DeviceName::parse("Bad\x00Name")
            .unwrap_err()
            .is_invalid_input()
    );

    let too_long = "a".repeat(MAX_DEVICE_NAME_LEN + 1);
    assert!(DeviceName::parse(&too_long).unwrap_err().is_invalid_input());

    let valid = DeviceName::parse("  Living Room Speaker  ").expect("valid name");
    assert_eq!(valid.as_str(), "Living Room Speaker");
    assert_eq!(valid.to_string(), "Living Room Speaker");
}

#[test]
fn static_hostname_derives_rfc1123_labels() {
    for (input, expected) in [
        ("Living Room Speaker", "living-room-speaker"),
        ("  --Deepak's Hi-Fi 2026!!  ", "deepak-s-hi-fi-2026"),
        ("DietPi", "dietpi"),
        ("🎵🎵🎵", DEFAULT_STATIC_HOSTNAME),
    ] {
        let name = DeviceName::parse(input).expect("valid input");
        let host = StaticHostname::from_device_name(&name);
        assert_eq!(host.as_str(), expected);
        assert_eq!(host.to_string(), expected);
    }

    let long_input = "A".repeat(MAX_DEVICE_NAME_LEN);
    let long_name = DeviceName::parse(&long_input).expect("valid 64-char name");
    let long_host = StaticHostname::from_device_name(&long_name);
    assert_eq!(long_host.as_str().len(), MAX_STATIC_HOSTNAME_LEN);
}

#[test]
fn system_setup_mock_synchronizes_bluetooth_hostname_and_upmpdcli() {
    let (bt, bt_mock) = BluetoothDevice::new_mocked();
    let (setup, ctrl) = SystemSetup::new_mocked();

    let outcome = setup
        .set_device_name(&bt, Some("hci0"), "  Studio Monitor 1  ")
        .expect("set_device_name succeeds");

    assert_eq!(outcome.device_name.as_str(), "Studio Monitor 1");
    assert_eq!(outcome.static_hostname.as_str(), "studio-monitor-1");

    let adapter = bt.adapter_info().unwrap().expect("adapter exists");
    assert_eq!(adapter.alias.as_ref(), "Studio Monitor 1");
    assert_eq!(ctrl.pretty_hostname().as_deref(), Some("Studio Monitor 1"));
    assert_eq!(ctrl.static_hostname().as_deref(), Some("studio-monitor-1"));
    assert_eq!(
        ctrl.usb_gadget_product().as_deref(),
        Some("Studio Monitor 1")
    );
    assert_eq!(
        ctrl.restarted_units(),
        vec![Box::<str>::from("upmpdcli.service")]
    );

    // Fault on Bluetooth propagates as SystemError::is_bluetooth.
    bt_mock.set_fault(Some("bt fault".into()));
    let bt_err = setup
        .set_device_name(&bt, Some("hci0"), "Other")
        .unwrap_err();
    assert!(bt_err.is_bluetooth());
    assert!(bt_err.source().is_some());
    assert!(bt_err.summary().contains("Bluetooth error"));
    bt_mock.set_fault(None);

    // Fault on SystemSetup mock propagates cleanly without mutating BlueZ alias.
    ctrl.set_fault(Some("hostname1 denied".into()));
    let sys_err = setup
        .set_device_name(&bt, Some("hci0"), "Other")
        .unwrap_err();
    assert!(!sys_err.is_invalid_input());
    assert!(!sys_err.is_dbus());
    assert!(sys_err.source().is_none());
    assert!(sys_err.summary().contains("mock fault"));
    assert_eq!(
        bt.adapter_info().unwrap().unwrap().alias.as_ref(),
        "Studio Monitor 1"
    );

    let invalid = SystemError::invalid_input("bad");
    assert!(invalid.is_invalid_input());
    assert!(invalid.source().is_none());
}

#[test]
fn usb_gadget_product_updates_existing_file_and_skips_missing() {
    let dir = speaker_common::diag::ScopedTempDir::new("speaker-hostname-usb");
    let product_file = dir.path().join("product");

    // Missing file is a clean no-op.
    let (bt, _) = BluetoothDevice::new_mocked();
    let (setup, _) = SystemSetup::new_mocked_with_usb_path(&product_file);
    setup
        .set_device_name(&bt, Some("hci0"), "No File Yet")
        .expect("missing product file is a no-op");
    assert!(!product_file.exists());

    // Existing file is updated in place without touching directories.
    std::fs::write(&product_file, "Old Name").expect("seed product file");
    setup
        .set_device_name(&bt, Some("hci0"), "Studio Monitor 2")
        .expect("updates existing product file");
    assert_eq!(
        std::fs::read_to_string(&product_file).expect("read product file"),
        "Studio Monitor 2"
    );
}
