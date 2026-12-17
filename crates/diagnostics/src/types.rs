//! Strongly typed, JSON-serializable diagnostic snapshot and action models.

use serde::{Deserialize, Serialize};
use speaker_common::systemd::ServiceState;

/// Identifier for each diagnostic subsystem card and detail view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubsystemId {
    /// MA12070P / `HiFiBerry` amplifier via `audio-manager`.
    Amp,
    /// `CamillaDSP` audio processing pipeline.
    Dsp,
    /// Bluetooth adapter, paired/connected devices, and A2DP/AVRCP pipeline.
    Bluetooth,
    /// Physical hardware sensors (temperature, ambient light, rotary encoder).
    Hardware,
    /// Host `SoC` thermal, RAM, uptime/load, and systemd service states.
    System,
}

impl SubsystemId {
    /// All five subsystems in canonical UI display order.
    pub const ALL: [Self; 5] = [
        Self::Amp,
        Self::Dsp,
        Self::Bluetooth,
        Self::Hardware,
        Self::System,
    ];

    /// Stable slug identifier used across UI callbacks and JSON APIs.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Amp => "amp",
            Self::Dsp => "dsp",
            Self::Bluetooth => "bluetooth",
            Self::Hardware => "hardware",
            Self::System => "system",
        }
    }

    /// Parses a slug identifier back into a [`SubsystemId`].
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|id| id.key() == key)
    }

    /// Human-readable display title for cards and app-bar headers.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Amp => "Amplifier",
            Self::Dsp => "CamillaDSP",
            Self::Bluetooth => "Bluetooth",
            Self::Hardware => "Hardware Sensors",
            Self::System => "System & Services",
        }
    }
}

/// Overall health classification for a subsystem or individual metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    /// Operating normally within expected bounds.
    Healthy,
    /// Degraded, high load/temp, clipping, or non-fatal notice.
    Warning,
    /// Active hardware fault, failed service, or read error.
    Error,
    /// Hardware not present or daemon unreachable.
    Unavailable,
}

impl HealthStatus {
    /// Short human-readable badge label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Healthy => "OK",
            Self::Warning => "WARN",
            Self::Error => "FAULT",
            Self::Unavailable => "Offline",
        }
    }
}

/// A single key/value telemetry row (or section header) for detail views and JSON/web tables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagRow {
    /// Metric label or section header title.
    pub label: Box<str>,
    /// Formatted value (empty for section headers).
    pub value: Box<str>,
    /// Optional per-row health highlight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<HealthStatus>,
    /// `true` when this entry renders as a section header rather than a key/value row.
    #[serde(default)]
    pub is_header: bool,
}

impl DiagRow {
    /// Creates a section header row for grouping related telemetry.
    #[must_use]
    pub fn header(title: impl Into<Box<str>>) -> Self {
        Self {
            label: title.into(),
            value: "".into(),
            status: None,
            is_header: true,
        }
    }

    /// Creates a plain telemetry row without a health badge.
    #[must_use]
    pub fn new(label: impl Into<Box<str>>, value: impl Into<Box<str>>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            status: None,
            is_header: false,
        }
    }

    /// Creates a telemetry row with an explicit health highlight.
    #[must_use]
    pub fn with_status(
        label: impl Into<Box<str>>,
        value: impl Into<Box<str>>,
        status: HealthStatus,
    ) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            status: Some(status),
            is_header: false,
        }
    }
}

/// Overview card summary for one subsystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubsystemSummary {
    /// Subsystem identifier.
    pub id: SubsystemId,
    /// Display title.
    pub title: Box<str>,
    /// Concise 1-line primary metric shown on the overview card.
    pub summary: Box<str>,
    /// Secondary subtitle (e.g. bus/port or active state).
    pub subtitle: Box<str>,
    /// Card health badge.
    pub health: HealthStatus,
}

/// Amplifier diagnostics snapshot (produced by `audio-manager` and consumed by UI/web).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmpDiag {
    /// Health status of the amplifier subsystem.
    pub health: HealthStatus,
    /// Current volume percentage (`0..=100`).
    pub volume_percent: u8,
    /// Whether the amplifier is muted.
    pub muted: bool,
    /// Configured I2C bus number.
    pub i2c_bus: u8,
    /// Configured I2C address (e.g. `"0x20"`).
    pub i2c_address: Box<str>,
    /// Live power mode monitor string (e.g. `"PM3"`), if available.
    pub power_mode: Option<Box<str>>,
    /// PM2 modulation configuration string, if available.
    pub pm2_config: Option<Box<str>>,
    /// Internal DCU charge pump monitor string, if available.
    pub dcu_monitor: Option<Box<str>>,
    /// Active real-time fault names (empty when healthy).
    pub live_faults: Vec<Box<str>>,
    /// Latched historical fault names.
    pub latched_faults: Vec<Box<str>>,
    /// Optional error message if `audio-manager` or I2C read failed.
    pub error: Option<Box<str>>,
    /// Active listening profile label (e.g. `"Everyday"`, `"Custom"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listening_profile: Option<Box<str>>,
    /// Global master volume cap in dB (`-24..=0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_cap_db: Option<i8>,
    /// Active MA12070P power mode profile label (e.g. `"High Perf (PMP2)"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_mode_profile: Option<Box<str>>,
    /// Whether the hardware output limiter is enabled (`0x36` bit 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limiter_enabled: Option<bool>,
    /// Limiter threshold in dBFS (`0x47`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limiter_threshold_dbfs: Option<i16>,
    /// Limiter attack/release slew label (e.g. `"Normal / Normal"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limiter_slew: Option<Box<str>>,
    /// Whether MA12070P soft-clipping is enabled (`0x0A` bit 7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_clip: Option<bool>,
}

impl AmpDiag {
    /// Returns an unavailable placeholder when `audio-manager` cannot be reached.
    #[must_use]
    pub fn unavailable(reason: impl Into<Box<str>>) -> Self {
        Self {
            health: HealthStatus::Unavailable,
            volume_percent: 0,
            muted: true,
            i2c_bus: 1,
            i2c_address: "0x20".into(),
            power_mode: None,
            pm2_config: None,
            dcu_monitor: None,
            live_faults: Vec::new(),
            latched_faults: Vec::new(),
            error: Some(reason.into()),
            listening_profile: None,
            volume_cap_db: None,
            power_mode_profile: None,
            limiter_enabled: None,
            limiter_threshold_dbfs: None,
            limiter_slew: None,
            soft_clip: None,
        }
    }

    /// Formats the overview card summary and detail rows.
    #[must_use]
    pub fn to_summary(&self) -> SubsystemSummary {
        let summary = if let Some(err) = &self.error {
            err.clone()
        } else if !self.live_faults.is_empty() {
            format!("{} live fault(s)", self.live_faults.len()).into()
        } else if !self.latched_faults.is_empty() {
            format!("{} latched fault(s)", self.latched_faults.len()).into()
        } else if self.muted {
            format!("Muted · {}%", self.volume_percent).into()
        } else {
            format!("Active · {}%", self.volume_percent).into()
        };
        let subtitle = self
            .power_mode
            .as_deref()
            .map_or_else(
                || format!("I2C {} @ {}", self.i2c_bus, self.i2c_address),
                |pm| format!("{pm} · I2C {} @ {}", self.i2c_bus, self.i2c_address),
            )
            .into();
        SubsystemSummary {
            id: SubsystemId::Amp,
            title: SubsystemId::Amp.title().into(),
            summary,
            subtitle,
            health: self.health,
        }
    }

    /// Builds detail telemetry rows for the Amplifier detail view.
    #[must_use]
    pub fn detail_rows(&self) -> Vec<DiagRow> {
        let mut rows = vec![
            DiagRow::with_status("Status", self.health.label(), self.health),
            DiagRow::new("Volume", format!("{}%", self.volume_percent)),
            DiagRow::new("Mute", if self.muted { "Muted" } else { "Unmuted" }),
        ];
        if let Some(pm) = &self.power_mode {
            rows.push(DiagRow::new("Live Power Mode", pm.clone()));
        }
        if let Some(dcu) = &self.dcu_monitor {
            rows.push(DiagRow::new("Power Stage", dcu.clone()));
        }
        if self.listening_profile.is_some()
            || self.volume_cap_db.is_some()
            || self.power_mode_profile.is_some()
            || self.limiter_threshold_dbfs.is_some()
            || self.limiter_slew.is_some()
            || self.soft_clip.is_some()
        {
            rows.push(DiagRow::header("Configuration"));
            if let Some(profile) = &self.listening_profile {
                rows.push(DiagRow::new("Listening Profile", profile.clone()));
            }
            if let Some(cap) = self.volume_cap_db {
                rows.push(DiagRow::new("Max Volume Limit", format!("{cap} dB")));
            }
            if let Some(pmp) = &self.power_mode_profile {
                rows.push(DiagRow::new("Amp Power Mode", pmp.clone()));
            }
            if let Some(thr) = self.limiter_threshold_dbfs {
                rows.push(DiagRow::new("Limiter Threshold", format!("{thr} dBFS")));
            }
            if let Some(slew) = &self.limiter_slew {
                rows.push(DiagRow::new("Limiter Atk / Rel", slew.clone()));
            }
            if let Some(sc) = self.soft_clip {
                rows.push(DiagRow::new("Soft-Clipping", if sc { "On" } else { "Off" }));
            }
        }
        let live_text = if self.live_faults.is_empty() {
            "None".to_owned()
        } else {
            self.live_faults.join(", ")
        };
        rows.push(DiagRow::with_status(
            "Live Faults",
            live_text,
            if self.live_faults.is_empty() {
                HealthStatus::Healthy
            } else {
                HealthStatus::Error
            },
        ));
        let latched_text = if self.latched_faults.is_empty() {
            "None".to_owned()
        } else {
            self.latched_faults.join(", ")
        };
        rows.push(DiagRow::with_status(
            "Latched Faults",
            latched_text,
            if self.latched_faults.is_empty() {
                HealthStatus::Healthy
            } else {
                HealthStatus::Warning
            },
        ));
        if let Some(err) = &self.error {
            rows.push(DiagRow::with_status("Error", err.clone(), self.health));
        }
        rows
    }
}

/// `CamillaDSP` diagnostics snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DspDiag {
    /// Health status of the DSP subsystem.
    pub health: HealthStatus,
    /// Systemd `camilladsp.service` state.
    pub service: ServiceState,
    /// Processing state string (`Running`, `Paused`, `Inactive`, etc.).
    pub processing_state: Box<str>,
    /// `CamillaDSP` version string, if connected.
    pub version: Option<Box<str>>,
    /// Active config title, if reported.
    pub config_title: Option<Box<str>>,
    /// Capture sample rate in Hz, if active.
    pub capture_rate_hz: Option<u32>,
    /// Processing CPU load percentage.
    pub processing_load_pct: f32,
    /// Playback buffer fill percentage.
    pub buffer_fill_pct: f32,
    /// Clipped sample count since last reset/load.
    pub clipped_samples: u64,
    /// Peak capture dBFS across channels, if available.
    pub capture_peak_dbfs: Option<f32>,
    /// Peak playback dBFS across channels, if available.
    pub playback_peak_dbfs: Option<f32>,
    /// Optional connection/query error.
    pub error: Option<Box<str>>,
}

impl DspDiag {
    /// Creates an unavailable snapshot when `CamillaDSP` cannot be queried.
    #[must_use]
    pub fn unavailable(service: ServiceState, reason: impl Into<Box<str>>) -> Self {
        Self {
            health: HealthStatus::Unavailable,
            service,
            processing_state: "Unavailable".into(),
            version: None,
            config_title: None,
            capture_rate_hz: None,
            processing_load_pct: 0.0,
            buffer_fill_pct: 0.0,
            clipped_samples: 0,
            capture_peak_dbfs: None,
            playback_peak_dbfs: None,
            error: Some(reason.into()),
        }
    }

    /// Formats the overview card summary.
    #[must_use]
    pub fn to_summary(&self) -> SubsystemSummary {
        let summary = if let Some(err) = &self.error {
            err.clone()
        } else if let Some(rate) = self.capture_rate_hz {
            format!("{rate} Hz · {} clipped", self.clipped_samples).into()
        } else {
            format!(
                "{} · {} clipped",
                self.processing_state, self.clipped_samples
            )
            .into()
        };
        let subtitle = format!(
            "{} · Load {:.1}%",
            self.processing_state, self.processing_load_pct
        )
        .into();
        SubsystemSummary {
            id: SubsystemId::Dsp,
            title: SubsystemId::Dsp.title().into(),
            summary,
            subtitle,
            health: self.health,
        }
    }

    /// Builds detail telemetry rows for the DSP detail view.
    #[must_use]
    pub fn detail_rows(&self) -> Vec<DiagRow> {
        let mut rows = vec![
            DiagRow::with_status(
                "DSP Service",
                crate::system::friendly_service_state(self.service),
                self.health,
            ),
            DiagRow::new("Audio Processing", self.processing_state.clone()),
            DiagRow::new(
                "Sample Rate",
                self.capture_rate_hz
                    .map_or_else(|| "—".to_owned(), |r| format!("{r} Hz")),
            ),
            DiagRow::new(
                "Processing Load",
                format!("{:.1}%", self.processing_load_pct),
            ),
            DiagRow::new("Buffer Fill", format!("{:.1}%", self.buffer_fill_pct)),
            DiagRow::with_status(
                "Audio Clipping",
                if self.clipped_samples == 0 {
                    "None".to_owned()
                } else {
                    format!("{} sample(s)", self.clipped_samples)
                },
                if self.clipped_samples > 0 {
                    HealthStatus::Warning
                } else {
                    HealthStatus::Healthy
                },
            ),
        ];
        if let Some(ver) = &self.version {
            rows.push(DiagRow::new("Version", ver.clone()));
        }
        if let Some(title) = &self.config_title {
            rows.push(DiagRow::new("Config", title.clone()));
        }
        if let Some(peak) = self.capture_peak_dbfs {
            rows.push(DiagRow::new("Capture Peak", format!("{peak:.1} dBFS")));
        }
        if let Some(peak) = self.playback_peak_dbfs {
            rows.push(DiagRow::new("Playback Peak", format!("{peak:.1} dBFS")));
        }
        if let Some(err) = &self.error {
            rows.push(DiagRow::with_status("Error", err.clone(), self.health));
        }
        rows
    }
}

/// Bluetooth subsystem diagnostics snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtDiag {
    /// Health status of Bluetooth.
    pub health: HealthStatus,
    /// Whether the adapter is powered and services are active.
    pub operational: bool,
    /// Adapter name/alias, if detected.
    pub adapter_name: Option<Box<str>>,
    /// Adapter MAC address, if detected.
    pub adapter_address: Option<Box<str>>,
    /// Discoverable state.
    pub discoverable: bool,
    /// Pairable state.
    pub pairable: bool,
    /// Number of paired devices.
    pub paired_count: usize,
    /// Number of connected devices.
    pub connected_count: usize,
    /// Primary connected device name, if any.
    pub connected_device: Option<Box<str>>,
    /// Active `BlueALSA` codec name, if streaming.
    pub active_codec: Option<Box<str>>,
    /// Active playback status string, if available.
    pub playback_status: Option<Box<str>>,
    /// `bluetooth.service` state.
    pub bluetooth_service: ServiceState,
    /// `bluealsa.service` state.
    pub bluealsa_service: ServiceState,
    /// `bt-manager.service` state.
    pub bt_manager_service: ServiceState,
    /// Optional error message.
    pub error: Option<Box<str>>,
}

impl BtDiag {
    /// Creates an unavailable Bluetooth snapshot.
    #[must_use]
    pub fn unavailable(reason: impl Into<Box<str>>) -> Self {
        Self {
            health: HealthStatus::Unavailable,
            operational: false,
            adapter_name: None,
            adapter_address: None,
            discoverable: false,
            pairable: false,
            paired_count: 0,
            connected_count: 0,
            connected_device: None,
            active_codec: None,
            playback_status: None,
            bluetooth_service: ServiceState::NotFound,
            bluealsa_service: ServiceState::NotFound,
            bt_manager_service: ServiceState::NotFound,
            error: Some(reason.into()),
        }
    }

    /// Formats the overview card summary.
    #[must_use]
    pub fn to_summary(&self) -> SubsystemSummary {
        let summary = if let Some(err) = &self.error {
            err.clone()
        } else if let Some(dev) = &self.connected_device {
            if let Some(codec) = &self.active_codec {
                format!("{dev} · {codec}").into()
            } else {
                format!("Connected · {dev}").into()
            }
        } else if self.operational {
            format!("Ready · {} paired", self.paired_count).into()
        } else {
            "Radio Off / Inactive".into()
        };
        let subtitle = self.adapter_name.as_deref().unwrap_or("No Adapter").into();
        SubsystemSummary {
            id: SubsystemId::Bluetooth,
            title: SubsystemId::Bluetooth.title().into(),
            summary,
            subtitle,
            health: self.health,
        }
    }

    /// Builds detail telemetry rows for the Bluetooth detail view.
    #[must_use]
    pub fn detail_rows(&self) -> Vec<DiagRow> {
        let mut rows = vec![
            DiagRow::with_status(
                "Status",
                if self.operational {
                    "Ready"
                } else {
                    "Unavailable"
                },
                self.health,
            ),
            DiagRow::new(
                "Adapter",
                self.adapter_name.as_deref().unwrap_or("Unavailable"),
            ),
            DiagRow::new("Address", self.adapter_address.as_deref().unwrap_or("—")),
            DiagRow::new(
                "Visibility",
                format!(
                    "{} / {}",
                    if self.discoverable {
                        "Discoverable"
                    } else {
                        "Hidden"
                    },
                    if self.pairable { "Pairable" } else { "Locked" }
                ),
            ),
            DiagRow::new(
                "Connected Device",
                self.connected_device.as_deref().unwrap_or("None"),
            ),
            DiagRow::new("Paired Devices", self.paired_count.to_string()),
            DiagRow::new(
                "Audio Codec",
                self.active_codec.as_deref().unwrap_or("Idle"),
            ),
            DiagRow::new(
                "Media Playback",
                self.playback_status.as_deref().unwrap_or("Idle"),
            ),
            DiagRow::new(
                "Bluetooth Service",
                crate::system::friendly_service_state(self.bluetooth_service),
            ),
            DiagRow::new(
                "Bluetooth Audio",
                crate::system::friendly_service_state(self.bluealsa_service),
            ),
            DiagRow::new(
                "Bluetooth Manager",
                crate::system::friendly_service_state(self.bt_manager_service),
            ),
        ];
        if let Some(err) = &self.error {
            rows.push(DiagRow::with_status("Error", err.clone(), self.health));
        }
        rows
    }
}

/// One 1-Wire temperature sensor reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TempSensorEntry {
    /// Hardware 1-Wire sensor ID (e.g. `"28-00000abc1234"`).
    pub id: Box<str>,
    /// Reading in degrees Celsius.
    pub celsius: f32,
    /// Reading in degrees Fahrenheit.
    pub fahrenheit: f32,
}

/// Temperature subsystem diagnostics snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TempDiag {
    /// Health status of temperature sensors.
    pub health: HealthStatus,
    /// Discovered 1-Wire sensor readings.
    pub sensors: Vec<TempSensorEntry>,
    /// Optional read error.
    pub error: Option<Box<str>>,
}

impl TempDiag {
    /// Formats the overview card summary.
    #[must_use]
    pub fn to_summary(&self) -> SubsystemSummary {
        let summary = if let Some(first) = self.sensors.first() {
            format!("{:.1} °C ({:.1} °F)", first.celsius, first.fahrenheit).into()
        } else if let Some(err) = &self.error {
            err.clone()
        } else {
            "No sensors detected".into()
        };
        let subtitle = format!("{} sensor(s)", self.sensors.len()).into();
        SubsystemSummary {
            id: SubsystemId::Hardware,
            title: SubsystemId::Hardware.title().into(),
            summary,
            subtitle,
            health: self.health,
        }
    }

    /// Builds detail telemetry rows for the Temperature detail view.
    #[must_use]
    pub fn detail_rows(&self) -> Vec<DiagRow> {
        let mut rows = Vec::new();
        if self.sensors.is_empty() {
            rows.push(DiagRow::with_status(
                "Temperature Sensors",
                "None detected",
                self.health,
            ));
        } else {
            for (idx, sensor) in self.sensors.iter().enumerate() {
                rows.push(DiagRow::with_status(
                    format!("Sensor #{} ({})", idx + 1, sensor.id),
                    format!("{:.2} °C / {:.1} °F", sensor.celsius, sensor.fahrenheit),
                    self.health,
                ));
            }
        }
        if let Some(err) = &self.error {
            rows.push(DiagRow::with_status("Error", err.clone(), self.health));
        }
        rows
    }
}

/// Ambient light sensor & backlight diagnostics snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LightDiag {
    /// Health status of the light sensor.
    pub health: HealthStatus,
    /// Ambient illuminance in lux, if available.
    pub lux: Option<f32>,
    /// Ambient illuminance in foot-candles, if available.
    pub foot_candles: Option<f32>,
    /// I2C bus number.
    pub i2c_bus: u8,
    /// I2C address string (e.g. `"0x23"`).
    pub i2c_address: Box<str>,
    /// Whether auto-brightness mode is enabled.
    pub auto_brightness: bool,
    /// Current screen backlight percentage (`0..=100`), if known.
    pub backlight_percent: Option<u8>,
    /// Optional error message.
    pub error: Option<Box<str>>,
}

impl LightDiag {
    /// Formats the overview card summary.
    #[must_use]
    pub fn to_summary(&self) -> SubsystemSummary {
        let summary = if let Some(lux) = self.lux {
            format!("{lux:.1} lx").into()
        } else if !self.auto_brightness {
            "Manual Mode".into()
        } else if let Some(err) = &self.error {
            err.clone()
        } else {
            "Offline".into()
        };
        let subtitle = match (self.auto_brightness, self.backlight_percent) {
            (true, Some(pct)) => format!("Auto · Backlight {pct}%").into(),
            (false, Some(pct)) => format!("Manual · Backlight {pct}%").into(),
            (true, None) => "Auto Brightness".into(),
            (false, None) => format!("I2C {} @ {}", self.i2c_bus, self.i2c_address).into(),
        };
        SubsystemSummary {
            id: SubsystemId::Hardware,
            title: SubsystemId::Hardware.title().into(),
            summary,
            subtitle,
            health: self.health,
        }
    }

    /// Builds detail telemetry rows for the Light Sensor detail view.
    #[must_use]
    pub fn detail_rows(&self) -> Vec<DiagRow> {
        let mut rows = vec![
            DiagRow::with_status("Status", self.health.label(), self.health),
            DiagRow::new(
                "Ambient Light",
                self.lux
                    .map_or_else(|| "—".to_owned(), |l| format!("{l:.2} lx")),
            ),
            DiagRow::new(
                "Brightness (fc)",
                self.foot_candles
                    .map_or_else(|| "—".to_owned(), |fc| format!("{fc:.2} fc")),
            ),
            DiagRow::new(
                "Auto-Brightness",
                if self.auto_brightness {
                    "Enabled"
                } else {
                    "Manual"
                },
            ),
            DiagRow::new(
                "Screen Brightness",
                self.backlight_percent
                    .map_or_else(|| "—".to_owned(), |p| format!("{p}%")),
            ),
            DiagRow::new(
                "Sensor Bus",
                format!("Bus {} ({})", self.i2c_bus, self.i2c_address),
            ),
        ];
        if let Some(err) = &self.error {
            rows.push(DiagRow::with_status("Error", err.clone(), self.health));
        }
        rows
    }
}

/// Rotary encoder & RGB LED diagnostics snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderDiag {
    /// Health status of the rotary encoder.
    pub health: HealthStatus,
    /// Cumulative clockwise detents observed.
    pub cw_count: u64,
    /// Cumulative counter-clockwise detents observed.
    pub ccw_count: u64,
    /// Cumulative button press count.
    pub press_count: u64,
    /// Cumulative button release count.
    pub release_count: u64,
    /// Whether the push switch is currently pressed.
    pub switch_pressed: bool,
    /// Current RGB LED color description.
    pub led_color: Box<str>,
    /// Optional error message.
    pub error: Option<Box<str>>,
}

impl EncoderDiag {
    /// Formats the overview card summary.
    #[must_use]
    pub fn to_summary(&self) -> SubsystemSummary {
        let summary = if let Some(err) = &self.error {
            err.clone()
        } else {
            format!("CW {} · CCW {}", self.cw_count, self.ccw_count).into()
        };
        let subtitle = format!(
            "Btn: {} ({} presses)",
            if self.switch_pressed { "Down" } else { "Up" },
            self.press_count
        )
        .into();
        SubsystemSummary {
            id: SubsystemId::Hardware,
            title: SubsystemId::Hardware.title().into(),
            summary,
            subtitle,
            health: self.health,
        }
    }

    /// Builds detail telemetry rows for the Rotary Encoder detail view.
    #[must_use]
    pub fn detail_rows(&self) -> Vec<DiagRow> {
        let mut rows = vec![
            DiagRow::with_status("Status", self.health.label(), self.health),
            DiagRow::new("Clockwise Turns", self.cw_count.to_string()),
            DiagRow::new("Counter-Clockwise Turns", self.ccw_count.to_string()),
            DiagRow::new(
                "Push Switch",
                if self.switch_pressed {
                    "Pressed"
                } else {
                    "Released"
                },
            ),
            DiagRow::new("Press Count", self.press_count.to_string()),
            DiagRow::new("Release Count", self.release_count.to_string()),
            DiagRow::new("Indicator Light", self.led_color.clone()),
        ];
        if let Some(err) = &self.error {
            rows.push(DiagRow::with_status("Error", err.clone(), self.health));
        }
        rows
    }
}

/// Systemd unit status entry in [`SystemDiag`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceDiagStatus {
    /// Systemd unit name (e.g. `"audio-manager.service"`).
    pub unit: Box<str>,
    /// Current systemd unit state.
    pub state: ServiceState,
}

/// Host system & systemd services diagnostics snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemDiag {
    /// Overall system & services health.
    pub health: HealthStatus,
    /// `SoC` CPU temperature in °C, if readable.
    pub cpu_temp_c: Option<f32>,
    /// Used RAM in MiB, if readable.
    pub mem_used_mib: Option<u64>,
    /// Total RAM in MiB, if readable.
    pub mem_total_mib: Option<u64>,
    /// System uptime in whole seconds, if readable.
    pub uptime_secs: Option<u64>,
    /// 1-minute and 5-minute load averages, if readable.
    pub load_avg: Option<Box<str>>,
    /// Core appliance systemd unit states.
    pub services: Vec<ServiceDiagStatus>,
}

impl SystemDiag {
    /// Formats the overview card summary.
    #[must_use]
    pub fn to_summary(&self) -> SubsystemSummary {
        let temp_part = self
            .cpu_temp_c
            .map_or_else(|| "CPU —".to_owned(), |t| format!("CPU {t:.1} °C"));
        let mem_part = match (self.mem_used_mib, self.mem_total_mib) {
            (Some(u), Some(t)) => format!("{u}/{t} MiB"),
            _ => "RAM —".to_owned(),
        };
        let active = self.services.iter().filter(|s| s.state.is_active()).count();
        let total = self.services.len();
        SubsystemSummary {
            id: SubsystemId::System,
            title: SubsystemId::System.title().into(),
            summary: format!("{temp_part} · {mem_part}").into(),
            subtitle: format!("{active}/{total} services active").into(),
            health: self.health,
        }
    }

    /// Builds detail telemetry rows for the System & Services detail view.
    #[must_use]
    pub fn detail_rows(&self) -> Vec<DiagRow> {
        let mut rows = vec![
            DiagRow::new(
                "Processor Temp",
                self.cpu_temp_c
                    .map_or_else(|| "—".to_owned(), |t| format!("{t:.1} °C")),
            ),
            DiagRow::new(
                "Memory",
                match (self.mem_used_mib, self.mem_total_mib) {
                    (Some(u), Some(t)) => format!("{u} / {t} MiB"),
                    _ => "—".to_owned(),
                },
            ),
            DiagRow::new(
                "Uptime",
                self.uptime_secs
                    .map_or_else(|| "—".to_owned(), crate::system::format_uptime),
            ),
            DiagRow::new("System Load", self.load_avg.as_deref().unwrap_or("—")),
        ];
        for svc in &self.services {
            let status = match svc.state {
                ServiceState::Active => HealthStatus::Healthy,
                ServiceState::Inactive | ServiceState::NotFound => HealthStatus::Warning,
                ServiceState::Failed => HealthStatus::Error,
            };
            rows.push(DiagRow::with_status(
                crate::system::service_display_name(&svc.unit),
                crate::system::friendly_service_state(svc.state),
                status,
            ));
        }
        rows
    }
}

/// Complete point-in-time diagnostics snapshot across all 7 subsystems.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticsSnapshot {
    /// Human-readable `HH:MM:SS` timestamp for the live UI indicator.
    pub updated_at: Box<str>,
    /// Amplifier diagnostics.
    pub amp: AmpDiag,
    /// `CamillaDSP` diagnostics.
    pub dsp: DspDiag,
    /// Bluetooth diagnostics.
    pub bluetooth: BtDiag,
    /// 1-Wire temperature sensors diagnostics.
    pub temperature: TempDiag,
    /// Ambient light sensor & backlight diagnostics.
    pub light: LightDiag,
    /// Rotary encoder & RGB LED diagnostics.
    pub encoder: EncoderDiag,
    /// Host system & systemd services diagnostics.
    pub system: SystemDiag,
}

impl DiagnosticsSnapshot {
    /// Returns overview summaries for all 5 subsystems in canonical order.
    #[must_use]
    pub fn summaries(&self) -> [SubsystemSummary; 5] {
        [
            self.amp.to_summary(),
            self.dsp.to_summary(),
            self.bluetooth.to_summary(),
            self.hardware_summary(),
            self.system.to_summary(),
        ]
    }

    /// Builds the combined overview summary for Temperature, Light Sensor, and Rotary Encoder.
    #[must_use]
    pub fn hardware_summary(&self) -> SubsystemSummary {
        let temp_part = self
            .temperature
            .sensors
            .first()
            .map_or_else(|| "Temp —".to_owned(), |s| format!("{:.1} °C", s.celsius));
        let light_part = self.light.lux.map_or_else(
            || {
                if self.light.auto_brightness {
                    "Light —".to_owned()
                } else {
                    "Manual".to_owned()
                }
            },
            |lx| format!("{lx:.0} lx"),
        );
        let subtitle = format!(
            "Encoder: {} CW / {} CCW · Btn {}",
            self.encoder.cw_count,
            self.encoder.ccw_count,
            if self.encoder.switch_pressed {
                "Down"
            } else {
                "Up"
            }
        );
        let health = [
            self.temperature.health,
            self.light.health,
            self.encoder.health,
        ]
        .into_iter()
        .filter(|&h| h != HealthStatus::Unavailable)
        .max()
        .unwrap_or(HealthStatus::Unavailable);

        SubsystemSummary {
            id: SubsystemId::Hardware,
            title: SubsystemId::Hardware.title().into(),
            summary: format!("{temp_part} · {light_part}").into(),
            subtitle: subtitle.into(),
            health,
        }
    }

    /// Returns detail rows for the requested subsystem.
    #[must_use]
    pub fn detail_rows(&self, subsystem: SubsystemId) -> Vec<DiagRow> {
        match subsystem {
            SubsystemId::Amp => self.amp.detail_rows(),
            SubsystemId::Dsp => self.dsp.detail_rows(),
            SubsystemId::Bluetooth => self.bluetooth.detail_rows(),
            SubsystemId::Hardware => {
                let mut rows = vec![DiagRow::header("Temperature")];
                rows.extend(self.temperature.detail_rows());
                rows.push(DiagRow::header("Light Sensor"));
                rows.extend(self.light.detail_rows());
                rows.push(DiagRow::header("Rotary Encoder"));
                rows.extend(self.encoder.detail_rows());
                rows
            }
            SubsystemId::System => self.system.detail_rows(),
        }
    }
}

/// Safe interactive troubleshooting actions supported by Diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticsAction {
    /// Clear latched faults on the amplifier via `audio-manager` D-Bus.
    ClearAmpFaults,
    /// Reset `CamillaDSP`'s clipped sample counter.
    ResetDspClipped,
    /// Run a brief R -> G -> B -> Off LED test sweep on the rotary encoder.
    RunEncoderLedTest,
}

impl DiagnosticsAction {
    /// All supported troubleshooting actions.
    pub const ALL: [Self; 3] = [
        Self::ClearAmpFaults,
        Self::ResetDspClipped,
        Self::RunEncoderLedTest,
    ];

    /// Stable slug key for UI/web action dispatch.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::ClearAmpFaults => "clear_amp_faults",
            Self::ResetDspClipped => "reset_dsp_clipped",
            Self::RunEncoderLedTest => "run_encoder_led_test",
        }
    }

    /// Parses a slug key into a [`DiagnosticsAction`].
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.key() == key)
    }
}

/// Result of executing a [`DiagnosticsAction`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionOutcome {
    /// Whether the action succeeded.
    pub success: bool,
    /// Concise user-facing status message.
    pub message: Box<str>,
}
