//! Diagnostics collection backends (live hardware/D-Bus and mockable test backend).

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use speaker_bluetooth::BluetoothDevice;
use speaker_common::diag::foot_candles;
use speaker_common::runtime::run_blocking;
use speaker_common::systemd::ServiceState;
use speaker_dsp::DspDevice;
use speaker_hardware::temp::TempSensor;

use crate::amp_dbus::AudioManagerDiagProxy;
use crate::system::collect_system_diagnostics;
use crate::types::{
    ActionOutcome, AmpDiag, BtDiag, DiagnosticsAction, DiagnosticsSnapshot, DspDiag, EncoderDiag,
    HealthStatus, LightDiag, ServiceDiagStatus, SystemDiag, TempDiag, TempSensorEntry,
};

/// In-process light sensor telemetry provider (implemented by `screen-manager`).
pub trait LightTelemetry: Send + Sync {
    /// Reads the current light sensor & backlight diagnostic state.
    fn read_light(&self) -> LightDiag;
}

/// In-process rotary encoder telemetry provider & LED test runner.
pub trait EncoderTelemetry: Send + Sync {
    /// Reads the current rotary encoder counters, switch state, and LED color.
    fn read_encoder(&self) -> EncoderDiag;

    /// Runs a brief RGB LED test sweep and returns the outcome.
    fn run_led_test(&self) -> ActionOutcome;
}

/// Abstraction over live and mocked diagnostics collection + troubleshooting actions.
#[expect(
    clippy::double_must_use,
    reason = "async-trait injects #[must_use] on every desugared boxed-future signature"
)]
#[async_trait]
pub trait DiagnosticsBackend: Send + Sync {
    /// Collects a full point-in-time [`DiagnosticsSnapshot`].
    async fn collect_snapshot(&self) -> DiagnosticsSnapshot;

    /// Executes an interactive [`DiagnosticsAction`].
    async fn run_action(&self, action: DiagnosticsAction) -> ActionOutcome;
}

/// Formats the current wall-clock time as `HH:MM:SS` UTC/local-epoch modulo 24h.
#[must_use]
pub fn format_now_hms() -> Box<str> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let day_secs = secs % 86_400;
    let h = day_secs / 3_600;
    let m = (day_secs % 3_600) / 60;
    let s = day_secs % 60;
    format!("{h:02}:{m:02}:{s:02}").into()
}

/// Live diagnostics backend querying workspace crates, `audio-manager` D-Bus, and in-process sensors.
#[derive(Clone)]
pub struct LiveDiagnosticsBackend {
    dsp: DspDevice,
    bluetooth: Arc<tokio::sync::Mutex<Option<BluetoothDevice>>>,
    temp: TempSensor,
    light: Option<Arc<dyn LightTelemetry>>,
    encoder: Option<Arc<dyn EncoderTelemetry>>,
    amp_connection: Option<zbus::Connection>,
    amp_proxy: Arc<tokio::sync::Mutex<Option<AudioManagerDiagProxy<'static>>>>,
}

impl std::fmt::Debug for LiveDiagnosticsBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveDiagnosticsBackend")
            .field("has_light", &self.light.is_some())
            .field("has_encoder", &self.encoder.is_some())
            .finish_non_exhaustive()
    }
}

impl LiveDiagnosticsBackend {
    /// Creates a new live backend using default hardware/service endpoints.
    pub async fn new(
        light: Option<Arc<dyn LightTelemetry>>,
        encoder: Option<Arc<dyn EncoderTelemetry>>,
    ) -> Self {
        let bt = match BluetoothDevice::new().await {
            Ok(dev) => Some(dev),
            Err(e) => {
                tracing::warn!(error = %e.summary(), "Initial Bluetooth D-Bus connect failed; will retry lazily");
                None
            }
        };
        Self {
            dsp: DspDevice::new(),
            bluetooth: Arc::new(tokio::sync::Mutex::new(bt)),
            temp: TempSensor::new(),
            light,
            encoder,
            amp_connection: None,
            amp_proxy: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// Creates a live backend with explicit device handles (useful for mocked sub-devices).
    #[must_use]
    pub fn with_devices(
        dsp: DspDevice,
        bluetooth: BluetoothDevice,
        temp: TempSensor,
        light: Option<Arc<dyn LightTelemetry>>,
        encoder: Option<Arc<dyn EncoderTelemetry>>,
    ) -> Self {
        Self {
            dsp,
            bluetooth: Arc::new(tokio::sync::Mutex::new(Some(bluetooth))),
            temp,
            light,
            encoder,
            amp_connection: None,
            amp_proxy: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// Binds an explicit D-Bus connection for the `audio-manager` diagnostics proxy.
    ///
    /// Isolates the connection and proxy cache to this instance so existing
    /// clones are unaffected, and preserves the injected connection across
    /// `reset_amp_proxy` rebuilds.
    ///
    /// # Errors
    /// Returns a [`zbus::Error`] if building the proxy fails.
    #[doc(hidden)]
    pub async fn with_amp_connection(mut self, conn: &zbus::Connection) -> zbus::Result<Self> {
        let proxy = AudioManagerDiagProxy::builder(conn)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        self.amp_connection = Some(conn.clone());
        self.amp_proxy = Arc::new(tokio::sync::Mutex::new(Some(proxy)));
        Ok(self)
    }

    async fn get_amp_proxy(&self) -> Result<AudioManagerDiagProxy<'static>, Box<str>> {
        let mut guard = self.amp_proxy.lock().await;
        if let Some(proxy) = guard.as_ref() {
            return Ok(proxy.clone());
        }
        let conn = match &self.amp_connection {
            Some(c) => c.clone(),
            None => zbus::Connection::system()
                .await
                .map_err(|e| Box::<str>::from(format!("System D-Bus unavailable: {e}")))?,
        };
        let proxy = AudioManagerDiagProxy::builder(&conn)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(|e| Box::<str>::from(format!("audio-manager proxy failed: {e}")))?;
        *guard = Some(proxy.clone());
        Ok(proxy)
    }

    async fn reset_amp_proxy(&self) {
        *self.amp_proxy.lock().await = None;
    }

    async fn collect_amp(&self) -> AmpDiag {
        let proxy = match self.get_amp_proxy().await {
            Ok(p) => p,
            Err(msg) => return AmpDiag::unavailable(msg),
        };
        match proxy.get_diagnostics().await {
            Ok(json) => serde_json::from_str::<AmpDiag>(&json)
                .unwrap_or_else(|e| AmpDiag::unavailable(format!("Invalid amp JSON: {e}"))),
            Err(e) => {
                self.reset_amp_proxy().await;
                AmpDiag::unavailable(format!("audio-manager unreachable: {e}"))
            }
        }
    }

    async fn collect_dsp(&self) -> DspDiag {
        match self.dsp.read_status_async().await {
            Ok(status) => {
                let capture_peak = status.capture.peaks.iter().copied().reduce(f32::max);
                let playback_peak = status.playback.peaks.iter().copied().reduce(f32::max);
                let buffer_fill_pct = status.buffer_fill_percent();
                let health = if !status.service.is_active() {
                    HealthStatus::Error
                } else if status.clipped_samples > 0 || status.processing_load > 85.0 {
                    HealthStatus::Warning
                } else {
                    HealthStatus::Healthy
                };
                DspDiag {
                    health,
                    service: status.service,
                    processing_state: status.state.to_string().into(),
                    version: status.version,
                    config_title: status.config_title,
                    capture_rate_hz: status.capture_rate,
                    processing_load_pct: status.processing_load,
                    buffer_fill_pct,
                    clipped_samples: status.clipped_samples,
                    capture_peak_dbfs: capture_peak,
                    playback_peak_dbfs: playback_peak,
                    error: None,
                }
            }
            Err(e) => DspDiag::unavailable(ServiceState::Failed, e.summary()),
        }
    }

    async fn collect_bt(&self) -> BtDiag {
        let bt = {
            let mut guard = self.bluetooth.lock().await;
            if let Some(dev) = guard.as_ref() {
                dev.clone()
            } else {
                match BluetoothDevice::new().await {
                    Ok(dev) => {
                        *guard = Some(dev.clone());
                        dev
                    }
                    Err(e) => return BtDiag::unavailable(e.summary()),
                }
            }
        };
        match bt.status_async().await {
            Ok(status) => {
                let operational = status.is_operational();
                let connected = status.connected_devices();
                let connected_device = connected.first().map(|d| d.name.clone());
                let active_codec = status
                    .active_pcm()
                    .map(|p| p.selected_codec.clone())
                    .filter(|c| !c.is_empty());
                let playback_status = status
                    .playback_state()
                    .map(|p| format!("{:?}", p.status).into());
                let health = if !status.services.is_operational() {
                    HealthStatus::Error
                } else if operational {
                    HealthStatus::Healthy
                } else {
                    HealthStatus::Warning
                };
                BtDiag {
                    health,
                    operational,
                    adapter_name: status.adapter.as_ref().map(|a| a.alias.clone()),
                    adapter_address: status
                        .adapter
                        .as_ref()
                        .map(|a| a.address.to_string().into()),
                    discoverable: status.adapter.as_ref().is_some_and(|a| a.discoverable),
                    pairable: status.adapter.as_ref().is_some_and(|a| a.pairable),
                    paired_count: status.paired_devices().len(),
                    connected_count: connected.len(),
                    connected_device,
                    active_codec,
                    playback_status,
                    bluetooth_service: status.services.bluetoothd,
                    bluealsa_service: status.services.bluealsa,
                    bt_manager_service: status.services.bt_agent,
                    error: None,
                }
            }
            Err(e) => BtDiag::unavailable(e.summary()),
        }
    }

    async fn collect_temp(&self) -> TempDiag {
        let temp = self.temp.clone();
        match run_blocking("diag_temp_read", move || temp.read_all()).await {
            Ok(readings) => {
                let sensors: Vec<TempSensorEntry> = readings
                    .into_iter()
                    .map(|r| {
                        let c = r.temperature.celsius();
                        TempSensorEntry {
                            id: r.sensor_id.as_str().into(),
                            celsius: c,
                            fahrenheit: c.mul_add(1.8, 32.0),
                        }
                    })
                    .collect();
                let health = if sensors.is_empty() {
                    HealthStatus::Unavailable
                } else if sensors.iter().any(|s| s.celsius >= 70.0) {
                    HealthStatus::Error
                } else if sensors.iter().any(|s| s.celsius >= 60.0) {
                    HealthStatus::Warning
                } else {
                    HealthStatus::Healthy
                };
                TempDiag {
                    health,
                    sensors,
                    error: None,
                }
            }
            Err(e) => TempDiag {
                health: HealthStatus::Error,
                sensors: Vec::new(),
                error: Some(e.summary().into()),
            },
        }
    }

    fn collect_light(&self) -> LightDiag {
        if let Some(provider) = &self.light {
            return provider.read_light();
        }
        LightDiag {
            health: HealthStatus::Unavailable,
            lux: None,
            foot_candles: None,
            i2c_bus: 1,
            i2c_address: "0x23".into(),
            auto_brightness: false,
            backlight_percent: None,
            error: Some("Light telemetry adapter not attached".into()),
        }
    }

    fn collect_encoder(&self) -> EncoderDiag {
        if let Some(provider) = &self.encoder {
            return provider.read_encoder();
        }
        EncoderDiag {
            health: HealthStatus::Unavailable,
            cw_count: 0,
            ccw_count: 0,
            press_count: 0,
            release_count: 0,
            switch_pressed: false,
            led_color: "Off".into(),
            error: Some("Encoder telemetry adapter not attached".into()),
        }
    }

    async fn clear_amp_faults(&self) -> ActionOutcome {
        let proxy = match self.get_amp_proxy().await {
            Ok(p) => p,
            Err(msg) => {
                return ActionOutcome {
                    success: false,
                    message: msg,
                };
            }
        };
        match proxy.clear_faults().await {
            Ok(()) => ActionOutcome {
                success: true,
                message: "Amplifier faults cleared".into(),
            },
            Err(e) => {
                self.reset_amp_proxy().await;
                ActionOutcome {
                    success: false,
                    message: format!("Clear faults failed: {e}").into(),
                }
            }
        }
    }

    async fn reset_dsp_clipped(&self) -> ActionOutcome {
        match self.dsp.reset_clipped_samples_async().await {
            Ok(()) => ActionOutcome {
                success: true,
                message: "DSP clipped counter reset".into(),
            },
            Err(e) => ActionOutcome {
                success: false,
                message: format!("Reset clipped failed: {}", e.summary()).into(),
            },
        }
    }

    async fn run_encoder_led_test(&self) -> ActionOutcome {
        let Some(provider) = self.encoder.clone() else {
            return ActionOutcome {
                success: false,
                message: "Encoder adapter not attached".into(),
            };
        };
        match tokio::task::spawn_blocking(move || provider.run_led_test()).await {
            Ok(outcome) => outcome,
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(_) => ActionOutcome {
                success: false,
                message: "Encoder LED test cancelled".into(),
            },
        }
    }
}

#[async_trait]
impl DiagnosticsBackend for LiveDiagnosticsBackend {
    async fn collect_snapshot(&self) -> DiagnosticsSnapshot {
        let (amp, dsp, bluetooth, temperature, system_res) = tokio::join!(
            self.collect_amp(),
            self.collect_dsp(),
            self.collect_bt(),
            self.collect_temp(),
            tokio::task::spawn_blocking(collect_system_diagnostics),
        );
        let system = match system_res {
            Ok(system) => system,
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(_) => SystemDiag {
                health: HealthStatus::Unavailable,
                cpu_temp_c: None,
                mem_used_mib: None,
                mem_total_mib: None,
                uptime_secs: None,
                load_avg: None,
                services: Vec::new(),
            },
        };
        let light = self.collect_light();
        let encoder = self.collect_encoder();

        DiagnosticsSnapshot {
            updated_at: format_now_hms(),
            amp,
            dsp,
            bluetooth,
            temperature,
            light,
            encoder,
            system,
        }
    }

    async fn run_action(&self, action: DiagnosticsAction) -> ActionOutcome {
        match action {
            DiagnosticsAction::ClearAmpFaults => self.clear_amp_faults().await,
            DiagnosticsAction::ResetDspClipped => self.reset_dsp_clipped().await,
            DiagnosticsAction::RunEncoderLedTest => self.run_encoder_led_test().await,
        }
    }
}

/// Helper to build a [`LightDiag`] from a lux reading and UI brightness state.
#[must_use]
pub fn light_diag_from_reading(
    lux: Result<f32, Box<str>>,
    i2c_bus: u8,
    i2c_address: impl Into<Box<str>>,
    auto_brightness: bool,
    backlight_percent: Option<u8>,
) -> LightDiag {
    match lux {
        Ok(val) if val.is_finite() && val >= 0.0 => LightDiag {
            health: HealthStatus::Healthy,
            lux: Some(val),
            foot_candles: Some(foot_candles(val)),
            i2c_bus,
            i2c_address: i2c_address.into(),
            auto_brightness,
            backlight_percent,
            error: None,
        },
        Ok(_) => LightDiag {
            health: HealthStatus::Error,
            lux: None,
            foot_candles: None,
            i2c_bus,
            i2c_address: i2c_address.into(),
            auto_brightness,
            backlight_percent,
            error: Some("Non-finite illuminance reading".into()),
        },
        Err(err) => LightDiag {
            health: HealthStatus::Error,
            lux: None,
            foot_candles: None,
            i2c_bus,
            i2c_address: i2c_address.into(),
            auto_brightness,
            backlight_percent,
            error: Some(err),
        },
    }
}

/// Deterministic mock [`DiagnosticsBackend`] for integration and UI tests.
#[derive(Debug, Clone)]
pub struct MockDiagnosticsBackend {
    snapshot: Arc<Mutex<DiagnosticsSnapshot>>,
    actions: Arc<Mutex<Vec<DiagnosticsAction>>>,
}

impl Default for MockDiagnosticsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockDiagnosticsBackend {
    /// Creates a healthy baseline mock diagnostics backend.
    #[must_use]
    pub fn new() -> Self {
        Self {
            snapshot: Arc::new(Mutex::new(Self::default_snapshot())),
            actions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn default_amp_diag() -> AmpDiag {
        AmpDiag {
            health: HealthStatus::Healthy,
            volume_percent: 45,
            muted: false,
            i2c_bus: 1,
            i2c_address: "0x20".into(),
            power_mode: Some(speaker_hardware::PowerModeMon::Pm3.label().into()),
            pm2_config: Some("BD".into()),
            dcu_monitor: Some("Normal".into()),
            live_faults: Vec::new(),
            latched_faults: Vec::new(),
            error: None,
            listening_profile: Some(speaker_hardware::ListeningProfile::Everyday.label().into()),
            volume_cap_db: Some(0),
            power_mode_profile: Some(speaker_hardware::PowerModeProfile::Pmp2.label().into()),
            limiter_enabled: Some(true),
            limiter_threshold_dbfs: Some(-4),
            limiter_slew: Some(
                format!(
                    "{} / {}",
                    speaker_hardware::LimiterSlew::Normal.label(),
                    speaker_hardware::LimiterSlew::Normal.label()
                )
                .into(),
            ),
            soft_clip: Some(true),
        }
    }

    /// Returns a copy of the default healthy snapshot.
    #[must_use]
    pub fn default_snapshot() -> DiagnosticsSnapshot {
        DiagnosticsSnapshot {
            updated_at: "12:00:00".into(),
            amp: Self::default_amp_diag(),
            dsp: DspDiag {
                health: HealthStatus::Healthy,
                service: ServiceState::Active,
                processing_state: "Running".into(),
                version: Some("4.1.3".into()),
                config_title: Some("Speaker 2-Way".into()),
                capture_rate_hz: Some(48_000),
                processing_load_pct: 12.4,
                buffer_fill_pct: 50.0,
                clipped_samples: 0,
                capture_peak_dbfs: Some(-14.2),
                playback_peak_dbfs: Some(-16.5),
                error: None,
            },
            bluetooth: BtDiag {
                health: HealthStatus::Healthy,
                operational: true,
                adapter_name: Some("DietPi Speaker".into()),
                adapter_address: Some("B8:27:EB:12:34:56".into()),
                discoverable: false,
                pairable: true,
                paired_count: 2,
                connected_count: 1,
                connected_device: Some("Pixel 9".into()),
                active_codec: Some("LDAC".into()),
                playback_status: Some("Playing".into()),
                bluetooth_service: ServiceState::Active,
                bluealsa_service: ServiceState::Active,
                bt_manager_service: ServiceState::Active,
                error: None,
            },
            temperature: TempDiag {
                health: HealthStatus::Healthy,
                sensors: vec![TempSensorEntry {
                    id: "28-00000abc1234".into(),
                    celsius: 34.5,
                    fahrenheit: 94.1,
                }],
                error: None,
            },
            light: LightDiag {
                health: HealthStatus::Healthy,
                lux: Some(128.0),
                foot_candles: Some(foot_candles(128.0)),
                i2c_bus: 1,
                i2c_address: "0x23".into(),
                auto_brightness: true,
                backlight_percent: Some(65),
                error: None,
            },
            encoder: EncoderDiag {
                health: HealthStatus::Healthy,
                cw_count: 12,
                ccw_count: 4,
                press_count: 2,
                release_count: 2,
                switch_pressed: false,
                led_color: "RGB(0, 128, 255)".into(),
                error: None,
            },
            system: SystemDiag {
                health: HealthStatus::Healthy,
                cpu_temp_c: Some(46.2),
                mem_used_mib: Some(210),
                mem_total_mib: Some(924),
                uptime_secs: Some(3_725),
                load_avg: Some("0.24 / 0.18".into()),
                services: vec![
                    ServiceDiagStatus {
                        unit: "audio-manager.service".into(),
                        state: ServiceState::Active,
                    },
                    ServiceDiagStatus {
                        unit: "screen-manager.service".into(),
                        state: ServiceState::Active,
                    },
                ],
            },
        }
    }

    /// Replaces or mutates the mock snapshot.
    pub fn update_snapshot(&self, f: impl FnOnce(&mut DiagnosticsSnapshot)) {
        let mut guard = self.snapshot.lock().unwrap_or_else(|p| {
            tracing::warn!("MockDiagnosticsBackend snapshot mutex poisoned; recovering");
            p.into_inner()
        });
        f(&mut guard);
    }

    /// Returns all actions dispatched to this mock.
    #[must_use]
    pub fn recorded_actions(&self) -> Vec<DiagnosticsAction> {
        self.actions
            .lock()
            .unwrap_or_else(|p| {
                tracing::warn!("MockDiagnosticsBackend actions mutex poisoned; recovering");
                p.into_inner()
            })
            .clone()
    }
}

#[async_trait]
impl DiagnosticsBackend for MockDiagnosticsBackend {
    async fn collect_snapshot(&self) -> DiagnosticsSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|p| {
                tracing::warn!("MockDiagnosticsBackend snapshot mutex poisoned; recovering");
                p.into_inner()
            })
            .clone()
    }

    async fn run_action(&self, action: DiagnosticsAction) -> ActionOutcome {
        self.actions
            .lock()
            .unwrap_or_else(|p| {
                tracing::warn!("MockDiagnosticsBackend actions mutex poisoned; recovering");
                p.into_inner()
            })
            .push(action);
        match action {
            DiagnosticsAction::ClearAmpFaults => {
                self.update_snapshot(|s| {
                    s.amp.live_faults.clear();
                    s.amp.latched_faults.clear();
                    s.amp.health = HealthStatus::Healthy;
                });
                ActionOutcome {
                    success: true,
                    message: "Amplifier faults cleared".into(),
                }
            }
            DiagnosticsAction::ResetDspClipped => {
                self.update_snapshot(|s| {
                    s.dsp.clipped_samples = 0;
                    s.dsp.health = HealthStatus::Healthy;
                });
                ActionOutcome {
                    success: true,
                    message: "DSP clipped counter reset".into(),
                }
            }
            DiagnosticsAction::RunEncoderLedTest => {
                self.update_snapshot(|s| {
                    s.encoder.led_color = "Test Sweep OK".into();
                });
                ActionOutcome {
                    success: true,
                    message: "Encoder RGB LED test complete".into(),
                }
            }
        }
    }
}
