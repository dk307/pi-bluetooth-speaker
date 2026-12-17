//! In-process peer-to-peer D-Bus integration tests for amplifier settings on `org.speaker.AudioManager1`.

use std::sync::Arc;

use audio_manager::amp_controller::{AmpCommand, AmpController};
use audio_manager::amp_gpio::AmpGpio;
use audio_manager::{AmpState, AudioManagerInterface, MockAmpBackend, StateFile};
use speaker_hardware::AmpDevice;
use tempfile::tempdir;
use tokio::sync::mpsc;

#[tokio::test]
async fn dbus_amp_settings_methods_and_properties_roundtrip() {
    let dir = tempdir().expect("tempdir");
    let state_file = StateFile::new(dir.path().join("amp-state.json"));
    let (backend, _backend_ctrl) = MockAmpBackend::new_mocked();
    let (gpio, _gpio_mock) = AmpGpio::new_mocked();
    let (device, amp_mock) = AmpDevice::new_mocked();

    let mut controller = AmpController::new(
        Arc::new(backend),
        Arc::new(device),
        gpio,
        state_file.clone(),
        AmpState::default(),
    );
    controller
        .boot_init(AmpState::new(144, false).unwrap())
        .await
        .unwrap();

    let mirror = controller.mirror();
    let (cmd_tx, cmd_rx) = mpsc::channel::<AmpCommand>(16);
    let (shutdown_tx, shutdown_rx) = mpsc::channel::<()>(1);
    let ctrl_task = tokio::spawn(controller.run(cmd_rx, None, shutdown_rx, false));

    let iface = AudioManagerInterface::with_commands(mirror, state_file, cmd_tx);

    let (_bus, addr) = speaker_common::diag::spawn_private_bus();
    let _server_conn = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .name("org.speaker.AudioManager")
        .unwrap()
        .serve_at("/org/speaker/amp", iface)
        .unwrap()
        .build()
        .await
        .expect("server conn");
    let client_conn = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .expect("client conn");

    let proxy = zbus::Proxy::new(
        &client_conn,
        "org.speaker.AudioManager",
        "/org/speaker/amp",
        "org.speaker.AudioManager1",
    )
    .await
    .expect("proxy");

    // Defaults
    assert_eq!(
        proxy
            .get_property::<String>("ListeningProfile")
            .await
            .unwrap(),
        "everyday"
    );
    assert_eq!(proxy.get_property::<i16>("VolumeCapDb").await.unwrap(), 0);

    // Valid calls
    proxy
        .call_method("SetListeningProfile", &("late-night",))
        .await
        .unwrap();
    assert_eq!(
        proxy
            .get_property::<String>("ListeningProfile")
            .await
            .unwrap(),
        "late-night"
    );
    assert_eq!(
        proxy
            .get_property::<i16>("LimiterThresholdDbfs")
            .await
            .unwrap(),
        -18
    );
    assert!(!proxy.get_property::<bool>("SoftClip").await.unwrap());

    proxy
        .call_method("SetVolumeCapDb", &(-6_i16))
        .await
        .unwrap();
    assert_eq!(proxy.get_property::<i16>("VolumeCapDb").await.unwrap(), -6);

    // While a preset ('late-night') is active, individual tuning setters return D-Bus errors.
    proxy
        .call_method("SetPowerModeProfile", &("pmp4",))
        .await
        .unwrap_err();
    proxy
        .call_method("SetLimiterThresholdDbfs", &(-10_i16))
        .await
        .unwrap_err();
    proxy
        .call_method("SetLimiterSlew", &("fast", "slow"))
        .await
        .unwrap_err();
    proxy
        .call_method("SetSoftClip", &(true,))
        .await
        .unwrap_err();

    // Switching to 'custom' unlocks individual tuning setters.
    proxy
        .call_method("SetListeningProfile", &("custom",))
        .await
        .unwrap();
    assert_eq!(
        proxy
            .get_property::<String>("ListeningProfile")
            .await
            .unwrap(),
        "custom"
    );

    proxy
        .call_method("SetPowerModeProfile", &("pmp4",))
        .await
        .unwrap();
    assert_eq!(
        proxy
            .get_property::<String>("PowerModeProfile")
            .await
            .unwrap(),
        "pmp4"
    );

    proxy
        .call_method("SetLimiterThresholdDbfs", &(-10_i16))
        .await
        .unwrap();
    assert_eq!(
        proxy
            .get_property::<i16>("LimiterThresholdDbfs")
            .await
            .unwrap(),
        -10
    );

    proxy
        .call_method("SetLimiterSlew", &("fast", "slow"))
        .await
        .unwrap();
    assert_eq!(
        proxy.get_property::<String>("LimiterAttack").await.unwrap(),
        "fast"
    );
    assert_eq!(
        proxy
            .get_property::<String>("LimiterRelease")
            .await
            .unwrap(),
        "slow"
    );

    proxy.call_method("SetSoftClip", &(true,)).await.unwrap();
    assert!(proxy.get_property::<bool>("SoftClip").await.unwrap());
    assert!(amp_mock.mock_soft_clip_enabled());

    // Invalid inputs return D-Bus errors.
    proxy
        .call_method("SetListeningProfile", &("bogus",))
        .await
        .unwrap_err();
    proxy
        .call_method("SetVolumeCapDb", &(1_i16,))
        .await
        .unwrap_err();
    proxy
        .call_method("SetVolumeCapDb", &(200_i16,))
        .await
        .unwrap_err();
    proxy
        .call_method("SetPowerModeProfile", &("pmp1",))
        .await
        .unwrap_err();
    proxy
        .call_method("SetLimiterThresholdDbfs", &(-1_i16,))
        .await
        .unwrap_err();
    proxy
        .call_method("SetLimiterSlew", &("turbo", "slow"))
        .await
        .unwrap_err();

    // Reset
    proxy.call_method("ResetAmpDefaults", &()).await.unwrap();
    assert_eq!(
        proxy
            .get_property::<String>("ListeningProfile")
            .await
            .unwrap(),
        "everyday"
    );
    assert_eq!(proxy.get_property::<i16>("VolumeCapDb").await.unwrap(), 0);

    drop(proxy);
    drop(client_conn);
    drop(_server_conn);
    let _ = shutdown_tx.send(()).await;
    let _ = ctrl_task.await;
}
