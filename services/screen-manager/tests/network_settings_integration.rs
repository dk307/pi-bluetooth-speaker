//! Integration tests for the `NetworkManager` backend, worker, `VirtualKeyboard`,
//! and Material 3 Network Settings UI.

use std::net::Ipv4Addr;
use std::time::Duration;

use screen_manager::network::{
    DEFAULT_CHECKPOINT_TIMEOUT_SECS, IpTarget, Ipv4Cidr, Ipv4Config, NetworkClient, NetworkError,
    StaticIpv4Config, WifiSecurityKind,
};
use screen_manager::ui::{
    AppShell, Framebuffer, MainWindow, NetworkCommand, NetworkUiController, VirtualKeyboard,
    apply_network_update, parse_ipv4_modal_input, spawn_network_worker,
    spawn_network_worker_with_timeout, wifi_network_row,
};
use slint::{ComponentHandle, Model};

#[test]
fn ipv4_cidr_and_static_config_validation() {
    let valid = Ipv4Cidr::parse_str("192.168.1.50/24").expect("valid cidr");
    assert_eq!(valid.addr, Ipv4Addr::new(192, 168, 1, 50));
    assert_eq!(valid.prefix, 24);
    assert_eq!(valid.to_string(), "192.168.1.50/24");

    // Default /24 when prefix omitted
    let no_prefix = Ipv4Cidr::parse_str("10.0.0.5").expect("default /24");
    assert_eq!(no_prefix.prefix, 24);

    let _ = Ipv4Cidr::parse_str("").unwrap_err();
    let _ = Ipv4Cidr::parse_str("0.0.0.0/24").unwrap_err();
    let _ = Ipv4Cidr::parse_str("192.168.1.1/0").unwrap_err();
    let _ = Ipv4Cidr::parse_str("192.168.1.1/33").unwrap_err();
    let _ = Ipv4Cidr::parse_str("999.1.1.1/24").unwrap_err();
    let _ = Ipv4Cidr::parse_str("192.168.1.1/abc").unwrap_err();

    let static_cfg = StaticIpv4Config::parse_fields(
        "192.168.1.99/24",
        "192.168.1.1",
        "1.1.1.1, 8.8.8.8, 1.1.1.1",
    )
    .expect("valid static config");
    assert_eq!(static_cfg.gateway, Some(Ipv4Addr::new(192, 168, 1, 1)));
    assert_eq!(
        static_cfg.dns,
        vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)]
    );

    let _ = StaticIpv4Config::parse_fields("192.168.1.99/24", "0.0.0.0", "").unwrap_err();
    let _ = StaticIpv4Config::parse_fields("192.168.1.99/24", "bad-gw", "").unwrap_err();
    let _ = StaticIpv4Config::parse_fields("192.168.1.99/24", "", "0.0.0.0").unwrap_err();
    let _ = StaticIpv4Config::parse_fields("192.168.1.99/24", "", "bad-dns").unwrap_err();

    assert_eq!(
        parse_ipv4_modal_input(false, "", "", "").expect("dhcp"),
        Ipv4Config::Dhcp
    );
    let _ =
        parse_ipv4_modal_input(true, "10.0.0.50/24", "10.0.0.1", "1.1.1.1").expect("valid static");
}

#[test]
fn network_error_predicates_and_summaries() {
    let e1 = NetworkError::invalid_credentials("bad psk");
    assert!(e1.is_invalid_credentials());
    assert!(e1.summary().contains("bad psk"));

    let e2 = NetworkError::timeout("30s");
    assert!(e2.is_timeout());
    assert!(e2.to_string().contains("30s"));

    let e3 = NetworkError::not_found("eth0");
    assert!(e3.is_not_found());

    let e4 = NetworkError::invalid_input("empty");
    assert!(e4.is_invalid_input());

    let e5 = NetworkError::dbus("bus closed");
    assert!(e5.is_dbus());

    let e6 = NetworkError::cancelled("aborted");
    assert!(e6.is_cancelled());
}

#[tokio::test]
async fn mock_backend_wifi_and_static_ip_checkpoint_lifecycle() {
    let (client, ctrl) = NetworkClient::new_mocked();

    let snap = client.snapshot().await.expect("initial snapshot");
    assert!(snap.wifi_enabled);
    assert!(snap.ethernet.is_some());
    assert_eq!(snap.wifi_networks.len(), 4);
    assert_eq!(snap.wifi_networks[0].ssid.as_ref(), "Studio-5G");
    assert!(snap.wifi_networks[0].connected);

    // Scan
    client.scan_wifi().await.expect("scan");
    assert_eq!(ctrl.scan_count(), 1);
    ctrl.fail_next_scan(NetworkError::timeout("scan timed out"));
    assert!(
        client
            .scan_wifi()
            .await
            .expect_err("injected scan err")
            .is_timeout()
    );

    // Connect to open network
    client
        .connect_wifi("Guest-Open", None, false)
        .await
        .expect("connect open");
    let snap = client.snapshot().await.expect("after connect");
    assert_eq!(snap.wifi_connected_ssid.as_deref(), Some("Guest-Open"));

    // Connect to hidden network
    client
        .connect_wifi("Hidden-Studio", Some("secretpass123"), true)
        .await
        .expect("connect hidden");
    let snap = client.snapshot().await.expect("after hidden");
    assert_eq!(snap.wifi_connected_ssid.as_deref(), Some("Hidden-Studio"));

    // Forget hidden network
    client.forget_wifi("Hidden-Studio").await.expect("forget");
    let snap = client.snapshot().await.expect("after forget");
    assert!(snap.wifi_connected_ssid.is_none());

    // Static IPv4 + Checkpoint Revert
    let static_cfg = Ipv4Config::Static(
        StaticIpv4Config::parse_fields("192.168.1.200/24", "192.168.1.1", "9.9.9.9")
            .expect("valid static"),
    );
    let target = IpTarget::Ethernet {
        interface: "eth0".into(),
        connection_uuid: None,
    };
    let handle = client
        .apply_ipv4_config(&target, &static_cfg, DEFAULT_CHECKPOINT_TIMEOUT_SECS)
        .await
        .expect("apply static")
        .expect("checkpoint handle");
    assert!(ctrl.has_active_checkpoint());

    let snap = client.snapshot().await.expect("static active");
    assert_eq!(
        snap.ethernet.as_ref().and_then(|e| e.ip4_cidr.as_deref()),
        Some("192.168.1.200/24")
    );

    client.revert_checkpoint(&handle).await.expect("revert");
    assert!(!ctrl.has_active_checkpoint());
    let snap = client.snapshot().await.expect("reverted");
    assert_eq!(
        snap.ethernet.as_ref().and_then(|e| e.ip4_cidr.as_deref()),
        Some("192.168.1.42/24")
    );

    // Static IPv4 + Checkpoint Keep
    let handle2 = client
        .apply_ipv4_config(&target, &static_cfg, DEFAULT_CHECKPOINT_TIMEOUT_SECS)
        .await
        .expect("apply static 2")
        .expect("checkpoint handle 2");
    client.keep_checkpoint(&handle2).await.expect("keep");
    assert!(!ctrl.has_active_checkpoint());

    // Factory reset
    client.factory_reset().await.expect("factory reset");
    assert_eq!(ctrl.factory_reset_count(), 1);
    let snap = client.snapshot().await.expect("post reset");
    assert!(!snap.ethernet.as_ref().expect("eth").is_static);
    assert!(snap.wifi_networks.iter().all(|w| !w.saved && !w.connected));
}

#[tokio::test]
async fn mock_backend_wifi_ipv4_and_fault_injection() {
    let (client, ctrl) = NetworkClient::new_mocked();
    let static_cfg = Ipv4Config::Static(
        StaticIpv4Config::parse_fields("192.168.1.200/24", "192.168.1.1", "9.9.9.9")
            .expect("valid static"),
    );

    client
        .connect_wifi("Office-Corp", Some("supersecret1"), false)
        .await
        .expect("connect wpa");
    let wifi_target = IpTarget::Wifi {
        ssid: "Office-Corp".into(),
        connection_uuid: None,
    };
    let wifi_cp = client
        .apply_ipv4_config(&wifi_target, &static_cfg, DEFAULT_CHECKPOINT_TIMEOUT_SECS)
        .await
        .expect("wifi static")
        .expect("wifi checkpoint");
    client.keep_checkpoint(&wifi_cp).await.expect("keep wifi");
    assert!(
        client
            .apply_ipv4_config(
                &wifi_target,
                &Ipv4Config::Dhcp,
                DEFAULT_CHECKPOINT_TIMEOUT_SECS
            )
            .await
            .expect("wifi dhcp")
            .is_none()
    );
    client.disconnect_wifi().await.expect("disconnect");

    ctrl.fail_next_connect(NetworkError::invalid_credentials("wrong psk"));
    assert!(
        client
            .connect_wifi("Office-Corp", Some("wrong"), false)
            .await
            .unwrap_err()
            .is_invalid_credentials()
    );
    ctrl.fail_next_apply_ip(NetworkError::dbus("nm failed"));
    assert!(
        client
            .apply_ipv4_config(&wifi_target, &Ipv4Config::Dhcp, 30)
            .await
            .unwrap_err()
            .is_dbus()
    );
    ctrl.fail_next_forget(NetworkError::not_found("missing"));
    assert!(
        client
            .forget_wifi("Office-Corp")
            .await
            .unwrap_err()
            .is_not_found()
    );

    let snap = client.snapshot().await.expect("snap");
    ctrl.set_snapshot(snap);
}

#[test]
fn network_worker_and_ui_controller_flow() {
    let (client, _ctrl) = NetworkClient::new_mocked();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let worker = spawn_network_worker(client, cmd_rx, ui_tx);

    // Initial snapshot arrives
    let initial = ui_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("initial update");
    assert!(initial.snapshot.ethernet.is_some());

    let mut gate = NetworkUiController::default();
    assert!(gate.accepts(&initial));
    assert!(!gate.accepts(&initial));

    // Trigger scan
    cmd_tx.send(NetworkCommand::ScanWifi).expect("send scan");
    let scanning = ui_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("scanning true");
    assert!(scanning.scanning);
    let scan_done = ui_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("scanning false");
    assert!(!scan_done.scanning);

    // Apply static IP -> keep checkpoint
    let cfg = parse_ipv4_modal_input(true, "192.168.1.88/24", "192.168.1.1", "1.1.1.1")
        .expect("valid cfg");
    cmd_tx
        .send(NetworkCommand::ApplyIpv4 {
            target: IpTarget::Ethernet {
                interface: "eth0".into(),
                connection_uuid: None,
            },
            config: cfg,
        })
        .expect("send apply ip");
    let _busy = ui_rx.recv_timeout(Duration::from_secs(2)).expect("busy");
    let cp = ui_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("checkpoint active");
    assert_eq!(cp.checkpoint_secs, Some(DEFAULT_CHECKPOINT_TIMEOUT_SECS));

    cmd_tx
        .send(NetworkCommand::KeepCheckpoint)
        .expect("send keep");
    let kept = ui_rx.recv_timeout(Duration::from_secs(2)).expect("kept");
    assert_eq!(kept.checkpoint_secs, None);
    assert_eq!(kept.toast.as_deref(), Some("Static IPv4 settings saved"));

    // Refresh, Connect, Disconnect, Forget, Apply DHCP, Revert, FactoryReset
    cmd_tx.send(NetworkCommand::Refresh).expect("send refresh");
    let _ = ui_rx.recv_timeout(Duration::from_secs(2)).expect("refresh");

    cmd_tx
        .send(NetworkCommand::ConnectWifi {
            ssid: "Guest-Open".into(),
            password: None,
            hidden: false,
        })
        .expect("send connect");
    let _ = ui_rx.recv_timeout(Duration::from_secs(2)).expect("busy");
    let connected = ui_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("connected");
    assert_eq!(connected.toast.as_deref(), Some("Connected to Guest-Open"));

    cmd_tx
        .send(NetworkCommand::DisconnectWifi)
        .expect("send disconnect");
    let disconnected = ui_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("disconnected");
    assert_eq!(disconnected.toast.as_deref(), Some("Disconnected Wi-Fi"));

    cmd_tx
        .send(NetworkCommand::ForgetWifi {
            ssid: "Lab-IoT-24".into(),
        })
        .expect("send forget");
    let forgot = ui_rx.recv_timeout(Duration::from_secs(2)).expect("forgot");
    assert_eq!(forgot.toast.as_deref(), Some("Forgot Lab-IoT-24"));

    cmd_tx
        .send(NetworkCommand::ApplyIpv4 {
            target: IpTarget::Ethernet {
                interface: "eth0".into(),
                connection_uuid: None,
            },
            config: Ipv4Config::Dhcp,
        })
        .expect("send dhcp");
    let _ = ui_rx.recv_timeout(Duration::from_secs(2)).expect("busy");
    let dhcp = ui_rx.recv_timeout(Duration::from_secs(2)).expect("dhcp");
    assert_eq!(dhcp.toast.as_deref(), Some("DHCP configuration applied"));

    cmd_tx
        .send(NetworkCommand::FactoryReset)
        .expect("send reset");
    let _ = ui_rx.recv_timeout(Duration::from_secs(2)).expect("busy");
    let reset = ui_rx.recv_timeout(Duration::from_secs(2)).expect("reset");
    assert_eq!(
        reset.toast.as_deref(),
        Some("Network settings reset to defaults")
    );

    drop(cmd_tx);
    worker.join().expect("worker clean exit");
}

#[test]
fn network_ui_offscreen_render_and_virtual_keyboard() {
    let mut fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("init platform");
    let main_window = MainWindow::new().expect("create MainWindow");
    let shell = AppShell::new(main_window);
    shell.window().show().expect("show MainWindow");

    let (client, _net_ctrl) = NetworkClient::new_mocked();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let _worker = spawn_network_worker(client, cmd_rx, ui_tx);

    // Wait for initial snapshot and apply to shell
    let initial = ui_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("initial snapshot");
    shell.wire_network(cmd_tx, ui_rx);
    shell.apply_network_update(&initial);

    // Verify Wi-Fi row mapping helper
    let row = wifi_network_row(&initial.snapshot.wifi_networks[0]);
    assert_eq!(row.ssid.as_str(), "Studio-5G");
    assert_eq!(row.security_label.as_str(), "WPA2");
    assert_eq!(shell.window().get_network_wifi_rows().row_count(), 4);

    // Open Network Settings screen
    shell.window().invoke_open_network_settings();
    assert!(shell.window().get_network_open());
    assert!(
        fb.render_frame_full_redraw(&window)
            .expect("render network overview")
    );

    // Open Wi-Fi password modal on unsaved secured row 2 (Office-Corp) + password-masked VirtualKeyboard + backspace
    shell.window().invoke_network_wifi_row_clicked(2);
    assert_eq!(shell.window().get_network_modal_mode(), 1);
    let vk = shell.window().global::<VirtualKeyboard>();
    vk.invoke_open_with_options("Wi-Fi Password".into(), "abc".into(), true, "text".into());
    assert!(vk.get_visible());
    assert!(vk.get_is_password());
    vk.invoke_push_key("!".into());
    assert_eq!(vk.get_current_text().as_str(), "abc!");
    vk.invoke_backspace();
    assert_eq!(vk.get_current_text().as_str(), "abc");
    assert!(
        fb.render_frame_full_redraw(&window)
            .expect("render wifi password modal + keyboard")
    );

    // Back closes keyboard first, then modal, then network screen
    shell.window().invoke_app_bar_back();
    assert!(!vk.get_visible());
    assert_eq!(shell.window().get_network_modal_mode(), 1);

    // Open IPv4 modal + NumericIpKeypad
    shell.window().invoke_network_eth_ip_clicked();
    assert_eq!(shell.window().get_network_modal_mode(), 2);
    vk.invoke_open_with_options(
        "IPv4 / CIDR".into(),
        "192.168.1.50/24".into(),
        false,
        "ip".into(),
    );
    assert_eq!(vk.get_layout_mode().as_str(), "ip");
    assert!(
        fb.render_frame_full_redraw(&window)
            .expect("render ipv4 modal + numeric keypad")
    );

    // Render checkpoint confirmation banner + no-ethernet snapshot + shell callbacks
    shell.window().invoke_app_bar_back(); // closes keyboard
    shell.window().invoke_app_bar_back(); // closes modal
    let mut with_cp = initial.clone();
    with_cp.checkpoint_secs = Some(25);
    with_cp.toast = Some("Test toast".into());
    apply_network_update(shell.window(), &with_cp);
    assert!(shell.window().get_network_checkpoint_active());
    assert!(
        fb.render_frame_full_redraw(&window)
            .expect("render checkpoint banner")
    );

    // Exercise additional shell callbacks (scan, wifi IP modal, invalid IPv4, checkpoint keep/revert, reset)
    exercise_shell_network_callbacks(&shell, &initial);

    // Close modal then network screen
    shell.window().invoke_app_bar_back();
    assert_eq!(shell.window().get_network_modal_mode(), 0);
    shell.window().invoke_app_bar_back();
    assert!(!shell.window().get_network_open());
}

fn exercise_shell_network_callbacks(
    shell: &AppShell,
    initial: &screen_manager::ui::NetworkUiUpdate,
) {
    shell.window().invoke_network_scan_clicked();
    shell.window().invoke_network_wifi_ip_clicked(0);
    assert_eq!(shell.window().get_network_modal_mode(), 2);
    shell.window().invoke_network_ipv4_apply_clicked(
        "eth".into(),
        "eth0".into(),
        true,
        "bad-ip".into(),
        "".into(),
        "".into(),
    );
    assert!(!shell.window().get_network_error_banner().is_empty());
    shell.window().invoke_network_ipv4_apply_clicked(
        "wifi".into(),
        "Studio-5G".into(),
        false,
        "".into(),
        "".into(),
        "".into(),
    );
    shell
        .window()
        .invoke_network_wifi_connect_submit("HiddenNet".into(), "pass12345".into(), true);
    shell.window().invoke_network_wifi_forget_clicked(0);
    shell.window().invoke_network_checkpoint_keep_clicked();
    shell.window().invoke_network_checkpoint_revert_clicked();
    shell
        .window()
        .invoke_network_factory_reset_confirm_clicked();
    shell.drain_network_updates();

    let mut no_eth = initial.clone();
    no_eth.snapshot.ethernet = None;
    apply_network_update(shell.window(), &no_eth);
    assert!(!shell.window().get_network_eth_present());
}

#[test]
fn wifi_security_kind_badges() {
    assert_eq!(WifiSecurityKind::Open.badge(), "Open");
    assert!(!WifiSecurityKind::Open.requires_auth());
    assert_eq!(WifiSecurityKind::WpaPsk.badge(), "WPA2");
    assert!(WifiSecurityKind::WpaPsk.requires_auth());
    assert_eq!(WifiSecurityKind::Wpa3Sae.badge(), "WPA3");
    assert_eq!(WifiSecurityKind::Enterprise.badge(), "802.1X");

    let cmd = NetworkCommand::ConnectWifi {
        ssid: "Home".into(),
        password: Some("my-secret-psk".into()),
        hidden: false,
    };
    let dbg = format!("{cmd:?}");
    assert!(!dbg.contains("my-secret-psk"));
    assert!(dbg.contains("[redacted]"));
}

fn recv(
    rx: &std::sync::mpsc::Receiver<screen_manager::ui::NetworkUiUpdate>,
) -> screen_manager::ui::NetworkUiUpdate {
    rx.recv_timeout(Duration::from_secs(5))
        .expect("worker update")
}

#[test]
fn worker_checkpoint_counts_down_then_reverts_on_expiry() {
    let (client, ctrl) = NetworkClient::new_mocked();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let worker = spawn_network_worker_with_timeout(client, cmd_rx, ui_tx, 2);
    let _initial = recv(&ui_rx);

    let cfg = parse_ipv4_modal_input(true, "192.168.1.77/24", "192.168.1.1", "").expect("cfg");
    cmd_tx
        .send(NetworkCommand::ApplyIpv4 {
            target: IpTarget::Ethernet {
                interface: "eth0".into(),
                connection_uuid: None,
            },
            config: cfg,
        })
        .expect("send");
    let _busy = recv(&ui_rx);
    assert_eq!(recv(&ui_rx).checkpoint_secs, Some(2));
    assert!(ctrl.has_active_checkpoint());

    // Tick 1: 2 -> 1; tick 2: expiry reverts with a toast.
    assert_eq!(recv(&ui_rx).checkpoint_secs, Some(1));
    let expired = recv(&ui_rx);
    assert_eq!(expired.checkpoint_secs, None);
    assert!(
        expired
            .toast
            .as_deref()
            .is_some_and(|t| t.contains("reverted"))
    );
    assert!(!ctrl.has_active_checkpoint());
    let eth_ip = expired.snapshot.ethernet.and_then(|e| e.ip4_cidr);
    assert_eq!(eth_ip.as_deref(), Some("192.168.1.42/24"));

    drop(cmd_tx);
    worker.join().expect("worker exit");
}

#[test]
fn worker_reports_errors_revert_and_external_changes() {
    let (client, ctrl) = NetworkClient::new_mocked();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let worker = spawn_network_worker(client, cmd_rx, ui_tx);
    let initial = recv(&ui_rx);

    // Failed apply surfaces an error banner and no checkpoint.
    ctrl.fail_next_apply_ip(NetworkError::timeout("slow"));
    let cfg = parse_ipv4_modal_input(true, "10.1.1.2/24", "", "").expect("cfg");
    cmd_tx
        .send(NetworkCommand::ApplyIpv4 {
            target: IpTarget::Ethernet {
                interface: "eth0".into(),
                connection_uuid: None,
            },
            config: cfg.clone(),
        })
        .expect("send");
    let _busy = recv(&ui_rx);
    let failed = recv(&ui_rx);
    assert!(
        failed
            .error_banner
            .as_deref()
            .is_some_and(|e| e.contains("slow"))
    );
    assert_eq!(failed.checkpoint_secs, None);

    // Apply again, then Revert via the UI command.
    cmd_tx
        .send(NetworkCommand::ApplyIpv4 {
            target: IpTarget::Ethernet {
                interface: "eth0".into(),
                connection_uuid: None,
            },
            config: cfg,
        })
        .expect("send");
    let _busy = recv(&ui_rx);
    assert!(recv(&ui_rx).checkpoint_secs.is_some());
    cmd_tx.send(NetworkCommand::RevertCheckpoint).expect("send");
    let reverted = recv(&ui_rx);
    assert_eq!(
        reverted.toast.as_deref(),
        Some("Reverted to previous IPv4 settings")
    );

    // Failed scan / forget produce banners.
    ctrl.fail_next_scan(NetworkError::dbus("no radio"));
    cmd_tx.send(NetworkCommand::ScanWifi).expect("send");
    let _scanning = recv(&ui_rx);
    assert!(recv(&ui_rx).error_banner.is_some());
    ctrl.fail_next_forget(NetworkError::not_found("gone"));
    cmd_tx
        .send(NetworkCommand::ForgetWifi {
            ssid: "Nope".into(),
        })
        .expect("send");
    assert!(recv(&ui_rx).error_banner.is_some());

    // External snapshot change is pushed without any command.
    std::thread::sleep(Duration::from_millis(200));
    let mut changed = initial.snapshot;
    changed.wifi_enabled = false;
    ctrl.set_snapshot(changed);
    let pushed = recv(&ui_rx);
    assert!(!pushed.snapshot.wifi_enabled);

    drop(cmd_tx);
    worker.join().expect("worker exit");
}

#[test]
fn network_command_debug_formats_all_variants_and_redacts_password() {
    let cmds = [
        NetworkCommand::Refresh,
        NetworkCommand::ScanWifi,
        NetworkCommand::ConnectWifi {
            ssid: "Studio-5G".into(),
            password: Some("supersecret".into()),
            hidden: true,
        },
        NetworkCommand::DisconnectWifi,
        NetworkCommand::ForgetWifi {
            ssid: "Studio-5G".into(),
        },
        NetworkCommand::ApplyIpv4 {
            target: IpTarget::Ethernet {
                interface: "eth0".into(),
                connection_uuid: None,
            },
            config: Ipv4Config::Dhcp,
        },
        NetworkCommand::KeepCheckpoint,
        NetworkCommand::RevertCheckpoint,
        NetworkCommand::FactoryReset,
    ];
    let rendered: Vec<String> = cmds.iter().map(|c| format!("{c:?}")).collect();
    assert_eq!(rendered[0], "Refresh");
    assert_eq!(rendered[1], "ScanWifi");
    assert!(rendered[2].contains("Studio-5G"));
    assert!(rendered[2].contains("[redacted]"));
    assert!(!rendered[2].contains("supersecret"));
    assert_eq!(rendered[3], "DisconnectWifi");
    assert!(rendered[4].contains("ForgetWifi"));
    assert!(rendered[5].contains("ApplyIpv4"));
    assert_eq!(rendered[6], "KeepCheckpoint");
    assert_eq!(rendered[7], "RevertCheckpoint");
    assert_eq!(rendered[8], "FactoryReset");
}

#[test]
fn mock_backend_connect_wifi_edge_cases() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let (client, _ctrl) = NetworkClient::new_mocked();
    rt.block_on(async {
        let empty = client
            .connect_wifi("   ", None, false)
            .await
            .expect_err("empty ssid");
        assert!(empty.is_invalid_input());

        let short_pw = client
            .connect_wifi("Office-Corp", Some("short"), false)
            .await
            .expect_err("short pw");
        assert!(short_pw.is_invalid_credentials());

        let missing = client
            .connect_wifi("OutOfRange", None, false)
            .await
            .expect_err("not in range");
        assert!(missing.is_not_found());

        let hidden_short = client
            .connect_wifi("HiddenNet", Some("123"), true)
            .await
            .expect_err("hidden short pw");
        assert!(hidden_short.is_invalid_credentials());

        client
            .connect_wifi("HiddenOpen", None, true)
            .await
            .expect("hidden open");
        let snap = client.snapshot().await.expect("snap");
        assert!(
            snap.wifi_networks
                .iter()
                .any(|n| n.ssid.as_ref() == "HiddenOpen" && n.connected)
        );
    });
}
