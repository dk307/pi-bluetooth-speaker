//! Integration tests for `audio_manager::daemon` (startup, D-Bus, and shutdown).

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use audio_manager::amp_backend::I2cAmpBackend;
use audio_manager::amp_gpio::AmpGpio;
use audio_manager::daemon::{
    AUDIO_MANAGER_BUS_NAME, AlsaDaemonDeps, I2cDaemonDeps, claim_dbus_name, load_persisted_state,
    run_alsa_with_deps, run_daemon, run_i2c_with_deps,
};
use audio_manager::{AmpError, AmpState, Config, MockAmpBackend, StateFile};
use speaker_common::diag::ScopedTempDir;
use speaker_dsp::DspDevice;
use tokio::sync::mpsc;

struct KillOnDrop(Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_private_bus() -> (KillOnDrop, String) {
    let mut daemon = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("dbus-daemon must be installed to run D-Bus integration tests");
    let mut address = String::new();
    BufReader::new(daemon.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let address = address.trim().to_owned();
    assert!(!address.is_empty());
    (KillOnDrop(daemon), address)
}

fn test_config(dir: &ScopedTempDir, dsp_watch_enabled: bool) -> Config {
    Config {
        state_path: dir.path().join("amp-state.json"),
        source_state_path: dir.path().join("source-state.json"),
        camilladsp_config_path: dir.path().join("camilladsp.yml"),
        dsp_watch_enabled,
        dsp_poll_interval_ms: 50,
        safety_tick: false,
        sources: Vec::new(),
        ..Config::default()
    }
}

#[tokio::test]
async fn load_persisted_state_returns_saved_or_default() {
    let dir = ScopedTempDir::new("audio-mgr-daemon-state");
    let path = dir.path().join("state.json");

    // Missing file falls back to defaults.
    let default_loaded = load_persisted_state(&path);
    assert_eq!(default_loaded, AmpState::default());

    // Valid saved state is loaded back.
    let saved = AmpState {
        level_raw: 0x30,
        muted: false,
        ..AmpState::default()
    };
    StateFile::new(&path).save(&saved).await.unwrap();
    let loaded = load_persisted_state(&path);
    assert_eq!(loaded, saved);
}

#[tokio::test]
async fn run_daemon_rejects_unsupported_control_mode() {
    let dir = ScopedTempDir::new("audio-mgr-bad-mode");
    let mut cfg = test_config(&dir, false);
    cfg.control_mode = "invalid-mode".to_string();

    let err = run_daemon(cfg).await.unwrap_err();
    assert!(
        err.to_string().contains("Unsupported control_mode"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn claim_dbus_name_succeeds_once_and_rejects_second_owner() {
    let (_bus, addr) = spawn_private_bus();
    let conn1 = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    let conn2 = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();

    let (fdo, name) = claim_dbus_name(&conn1).await.unwrap();
    assert_eq!(name.as_str(), AUDIO_MANAGER_BUS_NAME);

    let err = claim_dbus_name(&conn2).await.unwrap_err();
    let amp_err = err.downcast_ref::<AmpError>();
    assert!(matches!(amp_err, Some(AmpError::DBusNameTaken)));

    fdo.release_name(name).await.unwrap();
}

#[tokio::test]
async fn run_i2c_with_deps_exports_dbus_and_shuts_down_cleanly() {
    let (_bus, addr) = spawn_private_bus();
    let server_conn = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    let client_conn = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();

    let dir = ScopedTempDir::new("audio-mgr-i2c-daemon");
    let cfg = test_config(&dir, false);
    let state_path = cfg.state_path.clone();

    let (gpio, _gpio_mock) = AmpGpio::new_mocked();
    let (i2c_backend, _amp_mock) = I2cAmpBackend::new_mocked();
    let device = i2c_backend.device().clone();
    let (dsp_device, _dsp_mock) = DspDevice::new_mocked();
    let (shutdown_tx, shutdown_rx) = mpsc::channel(1);

    let task = tokio::spawn(run_i2c_with_deps(
        cfg,
        I2cDaemonDeps {
            gpio,
            backend: Arc::new(i2c_backend),
            device,
            dsp_device,
            connection: Some(server_conn),
            shutdown_rx: Some(shutdown_rx),
            notify_systemd: false,
        },
    ));

    // Wait briefly for D-Bus object export, then call SetLevel over D-Bus.
    let proxy = zbus::Proxy::new(
        &client_conn,
        AUDIO_MANAGER_BUS_NAME,
        "/org/speaker/amp",
        "org.speaker.AudioManager1",
    )
    .await
    .unwrap();

    let mut level_ok = false;
    for _ in 0..30 {
        if proxy.call::<_, _, ()>("SetLevel", &(40u8,)).await.is_ok() {
            level_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(level_ok, "SetLevel D-Bus call never succeeded");

    shutdown_tx.send(()).await.unwrap();
    task.await.unwrap().unwrap();
    assert!(
        state_path.exists(),
        "state file should be persisted on shutdown"
    );
}

#[tokio::test]
async fn run_i2c_with_deps_starts_sources_subsystem_when_enabled() {
    let (_bus, addr) = spawn_private_bus();
    let server_conn = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    let client_conn = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();

    let dir = ScopedTempDir::new("audio-mgr-i2c-sources");
    let mut cfg = test_config(&dir, true);
    cfg.sources = vec![audio_manager::SourceDefinition {
        id: audio_manager::SourceId::parse("usb").unwrap(),
        display_name: Box::from("USB"),
        priority: 40,
        capture: audio_manager::CaptureSpec::AlsaDirect {
            device: Box::from("nonexistent:0"),
            default_rate_hz: 48_000,
        },
        control: audio_manager::ControlSpec::None,
    }];

    let (gpio, _gpio_mock) = AmpGpio::new_mocked();
    let (i2c_backend, _amp_mock) = I2cAmpBackend::new_mocked();
    let device = i2c_backend.device().clone();
    let (dsp_device, _dsp_mock) = DspDevice::new_mocked();
    let (shutdown_tx, shutdown_rx) = mpsc::channel(1);

    let task = tokio::spawn(run_i2c_with_deps(
        cfg,
        I2cDaemonDeps {
            gpio,
            backend: Arc::new(i2c_backend),
            device,
            dsp_device,
            connection: Some(server_conn),
            shutdown_rx: Some(shutdown_rx),
            notify_systemd: false,
        },
    ));

    let mut last_err = None;
    let mut policy_ok = false;
    for _ in 0..50 {
        let sources_proxy = zbus::Proxy::new(
            &client_conn,
            AUDIO_MANAGER_BUS_NAME,
            audio_manager::AUDIO_SOURCES_OBJECT_PATH,
            audio_manager::AUDIO_SOURCES_INTERFACE,
        )
        .await
        .unwrap();
        match sources_proxy
            .get_property::<String>("AutoSwitchPolicy")
            .await
        {
            Ok(_) => {
                policy_ok = true;
                break;
            }
            Err(e) => last_err = Some(e),
        }
        if task.is_finished() {
            panic!("daemon task exited early: {:?}", task.await);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        policy_ok,
        "/org/speaker/sources should be exported: {last_err:?}"
    );

    shutdown_tx.send(()).await.unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn run_alsa_with_deps_restores_state_and_shuts_down() {
    let (_bus, addr) = spawn_private_bus();
    let server_conn = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();

    let dir = ScopedTempDir::new("audio-mgr-alsa-daemon");
    let mut cfg = test_config(&dir, false);
    cfg.control_mode = "alsa".to_string();
    let state_path = cfg.state_path.clone();

    let (backend, ctrl) = MockAmpBackend::new_mocked();
    let (shutdown_tx, shutdown_rx) = mpsc::channel(1);

    let task = tokio::spawn(run_alsa_with_deps(
        cfg,
        AlsaDaemonDeps {
            backend: Arc::new(backend),
            connection: Some(server_conn),
            shutdown_rx: Some(shutdown_rx),
            notify_systemd: false,
        },
    ));

    // Wait for initial write_state restore, then trigger shutdown.
    for _ in 0..30 {
        if ctrl.last_write().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ctrl.last_write().is_some());

    shutdown_tx.send(()).await.unwrap();
    task.await.unwrap().unwrap();
    assert!(state_path.exists());
}
