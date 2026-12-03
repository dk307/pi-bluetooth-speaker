//! Tests for the `NetworkManager` logic layer using an injected fake [`NmApi`],
//! plus the pure adapter helpers (`build_ipv4_patch`, `map_nm_error`).

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use screen_manager::network::nm_adapter::{build_ipv4_patch, map_nm_error};
use screen_manager::network::nm_api::{
    NmApi, NmProfileKind, NmSavedProfile, NmState, NmWifiDevice, NmWifiNetwork, NmWiredDevice,
};
use screen_manager::network::{
    IpTarget, Ipv4Config, NetworkClient, NetworkError, StaticIpv4Config, WifiSecurityKind,
};

#[derive(Debug, Default)]
struct FakeInner {
    state: NmState,
    calls: Vec<String>,
    /// Operation name whose next invocation fails with a D-Bus error.
    fail_op: Option<&'static str>,
}

#[derive(Debug, Default, Clone)]
struct FakeNm(Arc<Mutex<FakeInner>>);

impl FakeNm {
    fn with_state(state: NmState) -> Self {
        let fake = Self::default();
        fake.0.lock().unwrap().state = state;
        fake
    }
    fn fail(&self, op: &'static str) {
        self.0.lock().unwrap().fail_op = Some(op);
    }
    fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().calls.clone()
    }
    fn record(&self, op: &'static str, detail: &str) -> Result<(), NetworkError> {
        let mut g = self.0.lock().unwrap();
        g.calls.push(format!("{op}:{detail}"));
        if g.fail_op == Some(op) {
            g.fail_op = None;
            return Err(NetworkError::dbus(format!("injected {op} failure")));
        }
        Ok(())
    }
}

#[async_trait]
impl NmApi for FakeNm {
    async fn read_state(&self) -> Result<NmState, NetworkError> {
        self.record("read_state", "")?;
        Ok(self.0.lock().unwrap().state.clone())
    }
    async fn scan_wifi(&self) -> Result<(), NetworkError> {
        self.record("scan", "")
    }
    async fn connect_wifi(&self, ssid: &str, password: Option<&str>) -> Result<(), NetworkError> {
        self.record("connect", &format!("{ssid}/{password:?}"))
    }
    async fn connect_hidden_wifi(
        &self,
        ssid: &str,
        password: Option<&str>,
    ) -> Result<(), NetworkError> {
        self.record("connect_hidden", &format!("{ssid}/{password:?}"))
    }
    async fn disconnect_wifi(&self) -> Result<(), NetworkError> {
        self.record("disconnect", "")
    }
    async fn forget_wifi(&self, ssid: &str) -> Result<(), NetworkError> {
        self.record("forget", ssid)
    }
    async fn saved_uuid_for_ssid(&self, ssid: &str) -> Result<Option<String>, NetworkError> {
        self.record("uuid_for_ssid", ssid)?;
        Ok(self
            .0
            .lock()
            .unwrap()
            .state
            .saved
            .iter()
            .find(|s| matches!(&s.kind, NmProfileKind::Wifi { ssid: x } if x == ssid))
            .map(|s| s.uuid.clone()))
    }
    async fn update_ipv4(&self, uuid: &str, config: &Ipv4Config) -> Result<(), NetworkError> {
        self.record(
            "update_ipv4",
            &format!("{uuid}/{}", matches!(config, Ipv4Config::Dhcp)),
        )
    }
    async fn activate_profile(
        &self,
        uuid: &str,
        interface: Option<&str>,
    ) -> Result<(), NetworkError> {
        self.record("activate", &format!("{uuid}/{interface:?}"))
    }
    async fn checkpoint_create(
        &self,
        device_path: &str,
        timeout_secs: u32,
    ) -> Result<String, NetworkError> {
        self.record("cp_create", &format!("{device_path}/{timeout_secs}"))?;
        Ok("/cp/1".to_owned())
    }
    async fn checkpoint_destroy(&self, path: &str) -> Result<(), NetworkError> {
        self.record("cp_destroy", path)
    }
    async fn checkpoint_rollback(&self, path: &str) -> Result<(), NetworkError> {
        self.record("cp_rollback", path)
    }
    async fn delete_profile(&self, uuid: &str) -> Result<(), NetworkError> {
        self.record("delete", uuid)
    }
    async fn wait_for_change(&self) {
        self.0.lock().unwrap().calls.push("wait".to_owned());
    }
}

fn profile(uuid: &str, id: &str, kind: NmProfileKind, manual: bool) -> NmSavedProfile {
    NmSavedProfile {
        uuid: uuid.into(),
        id: id.into(),
        kind,
        interface_name: None,
        ipv4_manual: manual,
        gateway: manual.then_some(Ipv4Addr::new(10, 0, 0, 1)),
        dns: if manual {
            vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)]
        } else {
            vec![]
        },
    }
}

fn net(ssid: &str, strength: u8) -> NmWifiNetwork {
    NmWifiNetwork {
        ssid: ssid.into(),
        strength: Some(strength),
        security: WifiSecurityKind::WpaPsk,
        ..NmWifiNetwork::default()
    }
}

fn sample_state() -> NmState {
    let mut home = net("Home", 90);
    home.is_active = true;
    home.ip4_cidr = Some("10.0.0.5/24".into());
    home.bssid = Some("AA:BB".into());
    let mut corp = net("Corp", 70);
    corp.security = WifiSecurityKind::Enterprise;
    let mut wpa3 = net("Wpa3", 60);
    wpa3.security = WifiSecurityKind::Wpa3Sae;
    let mut open = net("Open", 50);
    open.security = WifiSecurityKind::Open;
    open.known = true;
    NmState {
        wifi_enabled: true,
        wired: vec![NmWiredDevice {
            interface: "eth0".into(),
            path: "/dev/1".into(),
            active_connection_id: Some("Wired".into()),
            activated: true,
            speed_mbps: Some(1000),
            ip4_cidr: Some("192.168.1.9/24".into()),
        }],
        wifi_devices: vec![NmWifiDevice {
            interface: "wlan0".into(),
            path: "/dev/2".into(),
        }],
        networks: vec![open, wpa3, corp, home, net("", 99)],
        saved: vec![
            profile("eth-uuid", "Wired", NmProfileKind::Ethernet, true),
            profile(
                "home-uuid",
                "Home",
                NmProfileKind::Wifi {
                    ssid: "Home".into(),
                },
                true,
            ),
            profile("vpn-uuid", "VPN", NmProfileKind::Other, false),
        ],
        active_wifi_ssid: Some("Home".into()),
    }
}

fn client(fake: &FakeNm) -> NetworkClient {
    NetworkClient::with_api(Arc::new(fake.clone()))
}

fn static_cfg() -> Ipv4Config {
    Ipv4Config::Static(
        StaticIpv4Config::parse_fields("10.0.0.50/24", "10.0.0.1", "9.9.9.9").unwrap(),
    )
}

#[tokio::test]
async fn snapshot_builds_ethernet_and_sorted_wifi_rows() {
    let fake = FakeNm::with_state(sample_state());
    let snap = client(&fake).snapshot().await.unwrap();

    let eth = snap.ethernet.unwrap();
    assert!(eth.connected && eth.carrier && eth.is_static);
    assert_eq!(eth.gateway.as_deref(), Some("10.0.0.1"));
    assert_eq!(eth.dns.as_deref(), Some("1.1.1.1, 8.8.8.8"));
    assert_eq!(eth.connection_uuid.as_deref(), Some("eth-uuid"));
    assert_eq!(eth.device_path.as_ref(), "/dev/1");

    let ssids: Vec<_> = snap.wifi_networks.iter().map(|n| n.ssid.as_ref()).collect();
    assert_eq!(
        ssids,
        ["Home", "Corp", "Wpa3", "Open"],
        "empty SSID dropped, connected first"
    );
    let kinds: Vec<_> = snap.wifi_networks.iter().map(|n| n.security).collect();
    assert_eq!(
        kinds,
        [
            WifiSecurityKind::WpaPsk,
            WifiSecurityKind::Enterprise,
            WifiSecurityKind::Wpa3Sae,
            WifiSecurityKind::Open
        ]
    );
    assert!(snap.wifi_networks[0].saved && snap.wifi_networks[0].is_static);
    assert!(snap.wifi_networks[3].saved, "known flag marks saved");
    assert_eq!(snap.wifi_connected_ssid.as_deref(), Some("Home"));
    assert_eq!(snap.wifi_ip4_cidr.as_deref(), Some("10.0.0.5/24"));
    assert_eq!(snap.wifi_gateway.as_deref(), Some("10.0.0.1"));
    assert_eq!(snap.wifi_dns.as_deref(), Some("1.1.1.1, 8.8.8.8"));
    assert_eq!(snap.wifi_interface.as_deref(), Some("wlan0"));
    assert_eq!(snap.wifi_device_path.as_deref(), Some("/dev/2"));
}

#[tokio::test]
async fn snapshot_handles_missing_devices_and_unsaved_ethernet() {
    let mut state = sample_state();
    state.saved.clear();
    state.active_wifi_ssid = None;
    state.wired[0].activated = false;
    state.wired[0].speed_mbps = Some(100);
    state.wifi_devices.clear();
    let fake = FakeNm::with_state(state);
    let snap = client(&fake).snapshot().await.unwrap();
    let eth = snap.ethernet.unwrap();
    assert!(!eth.connected && eth.carrier && !eth.is_static);
    assert_eq!(eth.connection_id.as_deref(), Some("Wired"));
    assert!(snap.wifi_interface.is_none() && snap.wifi_device_path.is_none());
    // Active SSID falls back to the connected network row; no profile => no gateway.
    assert_eq!(snap.wifi_connected_ssid.as_deref(), Some("Home"));
    assert!(snap.wifi_gateway.is_none() && snap.wifi_dns.is_none());

    let empty = FakeNm::with_state(NmState::default());
    let snap = client(&empty).snapshot().await.unwrap();
    assert!(snap.ethernet.is_none() && snap.wifi_networks.is_empty());
    assert!(!snap.wifi_enabled);
}

#[tokio::test]
async fn connect_variants_and_validation() {
    let fake = FakeNm::with_state(sample_state());
    let c = client(&fake);
    c.connect_wifi("Home", Some("pw"), false).await.unwrap();
    c.connect_wifi("Open", Some(""), false).await.unwrap();
    c.connect_wifi("Hid", Some("pw"), true).await.unwrap();
    c.scan_wifi().await.unwrap();
    c.disconnect_wifi().await.unwrap();
    c.forget_wifi("Home").await.unwrap();
    c.wait_for_change().await;
    assert!(
        c.connect_wifi("  ", None, false)
            .await
            .unwrap_err()
            .is_invalid_input()
    );
    let calls = fake.calls();
    assert!(calls.contains(&"connect:Home/Some(\"pw\")".to_owned()));
    assert!(
        calls.contains(&"connect:Open/None".to_owned()),
        "empty password means open"
    );
    assert!(calls.contains(&"connect_hidden:Hid/Some(\"pw\")".to_owned()));
    assert!(calls.contains(&"scan:".to_owned()) && calls.contains(&"wait".to_owned()));
}

#[tokio::test]
async fn apply_static_ethernet_creates_checkpoint_then_updates() {
    let fake = FakeNm::with_state(sample_state());
    let c = client(&fake);
    let target = IpTarget::Ethernet {
        interface: "eth0".into(),
        connection_uuid: Some("eth-uuid".into()),
    };
    let cp = c
        .apply_ipv4_config(&target, &static_cfg(), 30)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cp.path.as_ref(), "/cp/1");
    assert_eq!(cp.timeout_secs, 30);
    let calls = fake.calls();
    let order: Vec<_> = calls
        .iter()
        .filter(|c| c.starts_with("cp_") || c.starts_with("update") || c.starts_with("activate"))
        .cloned()
        .collect();
    assert_eq!(
        order,
        [
            "cp_create:/dev/1/30",
            "update_ipv4:eth-uuid/false",
            "activate:eth-uuid/Some(\"eth0\")"
        ]
    );
    c.keep_checkpoint(&cp).await.unwrap();
    c.revert_checkpoint(&cp).await.unwrap();
    assert!(fake.calls().contains(&"cp_destroy:/cp/1".to_owned()));
    assert!(fake.calls().contains(&"cp_rollback:/cp/1".to_owned()));
}

#[tokio::test]
async fn apply_dhcp_has_no_checkpoint_and_wifi_resolves_uuid() {
    let fake = FakeNm::with_state(sample_state());
    let c = client(&fake);
    let target = IpTarget::Wifi {
        ssid: "Home".into(),
        connection_uuid: None,
    };
    assert!(
        c.apply_ipv4_config(&target, &Ipv4Config::Dhcp, 30)
            .await
            .unwrap()
            .is_none()
    );
    let calls = fake.calls();
    assert!(calls.contains(&"uuid_for_ssid:Home".to_owned()));
    assert!(calls.contains(&"update_ipv4:home-uuid/true".to_owned()));
    assert!(calls.contains(&"activate:home-uuid/Some(\"wlan0\")".to_owned()));
    assert!(!calls.iter().any(|c| c.starts_with("cp_create")));
}

#[tokio::test]
async fn apply_errors_roll_back_and_report_not_found() {
    let eth = IpTarget::Ethernet {
        interface: "eth0".into(),
        connection_uuid: Some("eth-uuid".into()),
    };

    for failing in ["update_ipv4", "activate"] {
        let fake = FakeNm::with_state(sample_state());
        let c = client(&fake);
        fake.fail(failing);
        let err = c
            .apply_ipv4_config(&eth, &static_cfg(), 30)
            .await
            .unwrap_err();
        assert!(err.is_dbus());
        assert!(
            fake.calls().contains(&"cp_rollback:/cp/1".to_owned()),
            "{failing} reverts"
        );
    }

    let fake = FakeNm::with_state(sample_state());
    let c = client(&fake);
    fake.fail("cp_create");
    assert!(
        c.apply_ipv4_config(&eth, &static_cfg(), 30)
            .await
            .unwrap_err()
            .is_dbus()
    );

    // Missing device / profile cases.
    let empty = FakeNm::with_state(NmState::default());
    let c = client(&empty);
    assert!(
        c.apply_ipv4_config(&eth, &Ipv4Config::Dhcp, 30)
            .await
            .unwrap_err()
            .is_not_found()
    );
    let wifi = IpTarget::Wifi {
        ssid: "X".into(),
        connection_uuid: None,
    };
    assert!(
        c.apply_ipv4_config(&wifi, &Ipv4Config::Dhcp, 30)
            .await
            .unwrap_err()
            .is_not_found()
    );

    let mut state = sample_state();
    state.saved.retain(|s| s.kind == NmProfileKind::Ethernet);
    let fake = FakeNm::with_state(state);
    let c = client(&fake);
    let wifi = IpTarget::Wifi {
        ssid: "Home".into(),
        connection_uuid: None,
    };
    assert!(
        c.apply_ipv4_config(&wifi, &Ipv4Config::Dhcp, 30)
            .await
            .unwrap_err()
            .is_not_found()
    );
    let eth_no_uuid = IpTarget::Ethernet {
        interface: "eth0".into(),
        connection_uuid: None,
    };
    // Resolves `eth-uuid` from snapshot when `connection_uuid` is None.
    assert!(
        c.apply_ipv4_config(&eth_no_uuid, &Ipv4Config::Dhcp, 30)
            .await
            .unwrap()
            .is_none()
    );

    let mut no_saved = sample_state();
    no_saved.saved.clear();
    let c_no_saved = client(&FakeNm::with_state(no_saved));
    assert!(
        c_no_saved
            .apply_ipv4_config(&eth_no_uuid, &Ipv4Config::Dhcp, 30)
            .await
            .unwrap_err()
            .is_not_found()
    );
}

#[tokio::test]
async fn factory_reset_deletes_wifi_and_resets_static_ethernet() {
    let fake = FakeNm::with_state(sample_state());
    client(&fake).factory_reset().await.unwrap();
    let calls = fake.calls();
    assert!(calls.contains(&"delete:home-uuid".to_owned()));
    assert!(calls.contains(&"update_ipv4:eth-uuid/true".to_owned()));
    assert!(calls.contains(&"activate:eth-uuid/None".to_owned()));
    assert!(!calls.iter().any(|c| c.contains("vpn-uuid")));

    let fake = FakeNm::with_state(sample_state());
    let c = client(&fake);
    fake.fail("read_state");
    assert!(c.factory_reset().await.is_err());
    let fake = FakeNm::with_state(sample_state());
    let c = client(&fake);
    // Ensure a failing delete surfaces (first call is read_state, so fail later op).
    fake.fail("delete");
    assert!(c.factory_reset().await.is_err());
}

#[test]
fn ipv4_patch_for_dhcp_and_static() {
    let dhcp = build_ipv4_patch(&Ipv4Config::Dhcp).unwrap();
    assert_eq!(dhcp.remove.len(), 5);
    let overlay = dhcp.raw_overlay.unwrap();
    assert!(overlay["ipv4"].contains_key("method"));
    assert_eq!(overlay["ipv4"].len(), 1);

    let full = build_ipv4_patch(&static_cfg()).unwrap();
    assert_eq!(full.remove.len(), 0);
    let ipv4 = &full.raw_overlay.unwrap()["ipv4"];
    for key in ["method", "address-data", "gateway", "dns-data"] {
        assert!(ipv4.contains_key(key), "{key}");
    }

    let bare = Ipv4Config::Static(StaticIpv4Config::parse_fields("10.0.0.2/24", "", "").unwrap());
    let patch = build_ipv4_patch(&bare).unwrap();
    assert_eq!(patch.remove.len(), 3);
    let ipv4 = &patch.raw_overlay.unwrap()["ipv4"];
    assert!(!ipv4.contains_key("gateway") && !ipv4.contains_key("dns-data"));
}

#[test]
fn nm_errors_map_to_domain_kinds() {
    use nmrs::ConnectionError as E;
    assert!(map_nm_error(E::AuthFailed).is_invalid_credentials());
    assert!(map_nm_error(E::MissingPassword).is_invalid_credentials());
    assert!(map_nm_error(E::SupplicantConfigFailed).is_invalid_credentials());
    assert!(map_nm_error(E::Timeout).is_timeout());
    assert!(map_nm_error(E::SupplicantTimeout).is_timeout());
    assert!(map_nm_error(E::NotFound).is_not_found());
    assert!(map_nm_error(E::NoWifiDevice).is_not_found());
    assert!(map_nm_error(E::NoWiredDevice).is_not_found());
    assert!(map_nm_error(E::NoSavedConnection).is_not_found());
    assert!(map_nm_error(E::SavedConnectionNotFound("x".into())).is_not_found());
    assert!(map_nm_error(E::DhcpFailed).is_dbus());
}
