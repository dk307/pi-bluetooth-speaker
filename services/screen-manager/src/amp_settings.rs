//! Amplifier settings domain model, row projection, and D-Bus client.
//!
//! Communicates with `org.speaker.AudioManager1` (`/org/speaker/amp`) and
//! `org.speaker.AudioSources1` (`/org/speaker/sources`) on a background worker
//! thread (never on the Slint render thread).

use std::time::Duration;

use zbus::{Connection, Proxy};

pub use speaker_hardware::{
    LimiterSlew as AmpLimiterSlew, ListeningProfile as AmpListeningProfile,
    PowerModeProfile as AmpPowerModeProfile,
};

const AUDIO_MANAGER_DEST: &str = "org.speaker.AudioManager";
const AUDIO_MANAGER_AMP_PATH: &str = "/org/speaker/amp";
const AUDIO_MANAGER_IFACE: &str = "org.speaker.AudioManager1";
const AUDIO_SOURCES_PATH: &str = "/org/speaker/sources";
const AUDIO_SOURCES_IFACE: &str = "org.speaker.AudioSources1";
const DBUS_CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// Minimum global master volume cap in dB.
pub const MIN_VOLUME_CAP_DB: i8 = -24;
/// Maximum global master volume cap in dB (never positive gain).
pub const MAX_VOLUME_CAP_DB: i8 = 0;
/// Minimum UI/D-Bus limiter threshold in dBFS.
pub const MIN_LIMITER_THRESHOLD_DBFS: i16 = -24;
/// Maximum UI/D-Bus limiter threshold in dBFS (24 V PVDD knee margin).
pub const MAX_LIMITER_THRESHOLD_DBFS: i16 = -2;

fn step_slice<T: Copy + PartialEq>(all: &[T], current: T, dir: i32) -> T {
    let idx = all.iter().position(|&v| v == current).unwrap_or(0);
    let next = if dir >= 0 {
        (idx + 1) % all.len()
    } else {
        (idx + all.len() - 1) % all.len()
    };
    all[next]
}

/// UI cycling and D-Bus string helpers for shared hardware amplifier enums.
pub trait AmpSettingEnumExt: Sized {
    /// Canonical lowercase D-Bus identifier.
    fn as_dbus_str(&self) -> &'static str;
    /// Cycle to the next (`dir >= 0`) or previous (`dir < 0`) UI option.
    #[must_use]
    fn step(self, dir: i32) -> Self;
}

impl AmpSettingEnumExt for AmpListeningProfile {
    fn as_dbus_str(&self) -> &'static str {
        self.as_str()
    }

    fn step(self, dir: i32) -> Self {
        const ALL: [AmpListeningProfile; 5] = [
            AmpListeningProfile::Reference,
            AmpListeningProfile::Everyday,
            AmpListeningProfile::HighOutput,
            AmpListeningProfile::LateNight,
            AmpListeningProfile::Custom,
        ];
        step_slice(&ALL, self, dir)
    }
}

/// Global source auto-switch policy (`org.speaker.AudioSources1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AmpAutoSwitchPolicy {
    #[default]
    LastPlay,
    FirstPlay,
    Priority,
}

impl AmpAutoSwitchPolicy {
    /// D-Bus string representation.
    #[must_use]
    pub const fn as_dbus_str(self) -> &'static str {
        match self {
            Self::LastPlay => "last-play",
            Self::FirstPlay => "first-play",
            Self::Priority => "priority",
        }
    }

    /// Human-readable UI label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::LastPlay => "Last Played",
            Self::FirstPlay => "Keep Current",
            Self::Priority => "By Priority",
        }
    }

    /// Parse from a D-Bus string.
    ///
    /// # Errors
    /// Returns an error string when unrecognized.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "last-play" | "last_play" => Ok(Self::LastPlay),
            "first-play" | "first_play" => Ok(Self::FirstPlay),
            "priority" => Ok(Self::Priority),
            _ => Err(format!("unknown auto-switch policy '{raw}'")),
        }
    }

    /// Cycle through the 3 policies.
    #[must_use]
    pub fn step(self, dir: i32) -> Self {
        const ALL: [AmpAutoSwitchPolicy; 3] = [
            AmpAutoSwitchPolicy::LastPlay,
            AmpAutoSwitchPolicy::FirstPlay,
            AmpAutoSwitchPolicy::Priority,
        ];
        step_slice(&ALL, self, dir)
    }
}

impl AmpSettingEnumExt for AmpPowerModeProfile {
    fn as_dbus_str(&self) -> &'static str {
        self.as_str()
    }

    fn step(self, dir: i32) -> Self {
        const ALL: [AmpPowerModeProfile; 3] = [
            AmpPowerModeProfile::Pmp0,
            AmpPowerModeProfile::Pmp2,
            AmpPowerModeProfile::Pmp4,
        ];
        step_slice(&ALL, self, dir)
    }
}

impl AmpSettingEnumExt for AmpLimiterSlew {
    fn as_dbus_str(&self) -> &'static str {
        self.as_str()
    }

    fn step(self, dir: i32) -> Self {
        const ALL: [AmpLimiterSlew; 3] = [
            AmpLimiterSlew::Slow,
            AmpLimiterSlew::Normal,
            AmpLimiterSlew::Fast,
        ];
        step_slice(&ALL, self, dir)
    }
}

/// Snapshot of all Amplifier Settings shown in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmpSettingsSnapshot {
    pub listening_profile: AmpListeningProfile,
    pub volume_cap_db: i8,
    pub auto_switch_policy: AmpAutoSwitchPolicy,
    pub pm_profile: AmpPowerModeProfile,
    pub limiter_threshold_dbfs: i16,
    pub limiter_attack: AmpLimiterSlew,
    pub limiter_release: AmpLimiterSlew,
    pub soft_clip: bool,
}

impl Default for AmpSettingsSnapshot {
    fn default() -> Self {
        Self {
            listening_profile: AmpListeningProfile::Everyday,
            volume_cap_db: 0,
            auto_switch_policy: AmpAutoSwitchPolicy::LastPlay,
            pm_profile: AmpPowerModeProfile::Pmp2,
            limiter_threshold_dbfs: -4,
            limiter_attack: AmpLimiterSlew::Normal,
            limiter_release: AmpLimiterSlew::Normal,
            soft_clip: true,
        }
    }
}

impl AmpSettingsSnapshot {
    /// Applies a listening profile preset while keeping global settings intact.
    #[must_use]
    pub const fn with_profile(self, profile: AmpListeningProfile) -> Self {
        match profile.preset() {
            Some(preset) => Self {
                listening_profile: profile,
                pm_profile: preset.pm_profile,
                limiter_threshold_dbfs: preset.limiter_threshold_dbfs,
                limiter_attack: preset.limiter_attack,
                limiter_release: preset.limiter_release,
                soft_clip: preset.soft_clip,
                ..self
            },
            None => Self {
                listening_profile: profile,
                ..self
            },
        }
    }

    /// Applies an already-confirmed [`AmpSettingCommand`] to this snapshot.
    pub const fn apply_confirmed(&mut self, cmd: AmpSettingCommand) {
        match cmd {
            AmpSettingCommand::SetListeningProfile(p) => *self = self.with_profile(p),
            AmpSettingCommand::SetVolumeCapDb(db) => self.volume_cap_db = db,
            AmpSettingCommand::SetAutoSwitchPolicy(pol) => self.auto_switch_policy = pol,
            AmpSettingCommand::SetPowerModeProfile(pm) => self.pm_profile = pm,
            AmpSettingCommand::SetLimiterThreshold(dbfs) => self.limiter_threshold_dbfs = dbfs,
            AmpSettingCommand::SetLimiterSlew(a, r) => {
                self.limiter_attack = a;
                self.limiter_release = r;
            }
            AmpSettingCommand::SetSoftClip(en) => self.soft_clip = en,
            AmpSettingCommand::ResetDefaults => {
                *self = Self {
                    listening_profile: AmpListeningProfile::Everyday,
                    volume_cap_db: 0,
                    auto_switch_policy: AmpAutoSwitchPolicy::LastPlay,
                    pm_profile: AmpPowerModeProfile::Pmp2,
                    limiter_threshold_dbfs: -4,
                    limiter_attack: AmpLimiterSlew::Normal,
                    limiter_release: AmpLimiterSlew::Normal,
                    soft_clip: true,
                };
            }
        }
    }
}

/// Identifiers for every Amplifier Settings row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmpSettingId {
    /// Listening profile preset selector (`Reference`, `Everyday`, `High-Output`, `Late-Night`, `Custom`).
    ListeningProfile,
    /// Global master volume cap stepper (`-24..=0 dB`).
    VolumeCapDb,
    /// Global source auto-switch policy (`Last Played`, `Keep Current`, `By Priority`).
    AutoSwitchPolicy,
    /// MA12070P power mode profile (`Low Idle (PMP0)`, `High Perf (PMP2)`, `High Eff. (PMP4)`).
    PowerModeProfile,
    /// MA12070P VLP limiter threshold stepper (`-24..=-2 dBFS`).
    LimiterThresholdDbfs,
    /// Limiter attack slew rate (`Slow`, `Normal`, `Fast`).
    LimiterAttack,
    /// Limiter release slew rate (`Slow`, `Normal`, `Fast`).
    LimiterRelease,
    /// MA12070P soft-clipping two-option toggle (`Off` / `On`).
    SoftClip,
}

impl AmpSettingId {
    /// Canonical string key used in Slint `SettingRowItem.id`.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::ListeningProfile => "amp_listening_profile",
            Self::VolumeCapDb => "amp_volume_cap_db",
            Self::AutoSwitchPolicy => "amp_auto_switch_policy",
            Self::PowerModeProfile => "amp_pm_profile",
            Self::LimiterThresholdDbfs => "amp_limiter_threshold_dbfs",
            Self::LimiterAttack => "amp_limiter_attack",
            Self::LimiterRelease => "amp_limiter_release",
            Self::SoftClip => "amp_soft_clip",
        }
    }

    /// Parses a Slint `SettingRowItem.id` key into [`AmpSettingId`].
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "amp_listening_profile" => Some(Self::ListeningProfile),
            "amp_volume_cap_db" => Some(Self::VolumeCapDb),
            "amp_auto_switch_policy" => Some(Self::AutoSwitchPolicy),
            "amp_pm_profile" => Some(Self::PowerModeProfile),
            "amp_limiter_threshold_dbfs" => Some(Self::LimiterThresholdDbfs),
            "amp_limiter_attack" => Some(Self::LimiterAttack),
            "amp_limiter_release" => Some(Self::LimiterRelease),
            "amp_soft_clip" => Some(Self::SoftClip),
            _ => None,
        }
    }
}

/// Control kind matching Slint's `SettingControlKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmpControlKind {
    /// Numeric stepper (`-` / `+` buttons).
    Stepper,
    /// Two-option segmented toggle (`Off` / `On`).
    TwoOption,
    /// Multi-option selector (`<` / `>` chevrons).
    Selector,
}

/// Pure Rust projection of a single Amplifier Settings row.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors Slint SettingRowItem fields"
)]
pub struct AmpSettingRow {
    /// Row identifier.
    pub id: AmpSettingId,
    /// Human-readable row label.
    pub label: &'static str,
    /// `true` when locked by an active built-in preset.
    pub readonly: bool,
    /// UI control widget kind.
    pub kind: AmpControlKind,
    /// Formatted current value string (e.g. `"-4 dBFS"`).
    pub value_text: String,
    /// Whether decrement/previous button is enabled.
    pub can_decrease: bool,
    /// Whether increment/next button is enabled.
    pub can_increase: bool,
    /// Left option label for [`AmpControlKind::TwoOption`].
    pub left_label: &'static str,
    /// Right option label for [`AmpControlKind::TwoOption`].
    pub right_label: &'static str,
    /// Whether the right option is currently selected.
    pub right_selected: bool,
}

fn selector_row(
    id: AmpSettingId,
    label: &'static str,
    readonly: bool,
    value_text: &str,
) -> AmpSettingRow {
    AmpSettingRow {
        id,
        label,
        readonly,
        kind: AmpControlKind::Selector,
        value_text: value_text.to_string(),
        can_decrease: !readonly,
        can_increase: !readonly,
        left_label: "",
        right_label: "",
        right_selected: false,
    }
}

/// Projects all Amplifier Settings rows onto a single page.
///
/// Profile-controlled settings (`PowerModeProfile`, `LimiterThresholdDbfs`,
/// `LimiterAttack`, `LimiterRelease`, `SoftClip`) are marked `readonly: true`
/// when a preset is active and become editable only when `ListeningProfile::Custom`
/// is selected.
#[must_use]
pub fn amp_rows(s: &AmpSettingsSnapshot) -> Vec<AmpSettingRow> {
    let ro = s.listening_profile != AmpListeningProfile::Custom;
    vec![
        selector_row(
            AmpSettingId::ListeningProfile,
            "Listening Profile",
            false,
            s.listening_profile.label(),
        ),
        AmpSettingRow {
            id: AmpSettingId::VolumeCapDb,
            label: "Max Volume Limit",
            readonly: false,
            kind: AmpControlKind::Stepper,
            value_text: format!("{} dB", s.volume_cap_db),
            can_decrease: s.volume_cap_db > MIN_VOLUME_CAP_DB,
            can_increase: s.volume_cap_db < MAX_VOLUME_CAP_DB,
            left_label: "",
            right_label: "",
            right_selected: false,
        },
        selector_row(
            AmpSettingId::AutoSwitchPolicy,
            "Source Switching",
            false,
            s.auto_switch_policy.label(),
        ),
        selector_row(
            AmpSettingId::PowerModeProfile,
            "Amp Power Mode",
            ro,
            s.pm_profile.label(),
        ),
        AmpSettingRow {
            id: AmpSettingId::LimiterThresholdDbfs,
            label: "Limiter Threshold",
            readonly: ro,
            kind: AmpControlKind::Stepper,
            value_text: format!("{} dBFS", s.limiter_threshold_dbfs),
            can_decrease: !ro && s.limiter_threshold_dbfs > MIN_LIMITER_THRESHOLD_DBFS,
            can_increase: !ro && s.limiter_threshold_dbfs < MAX_LIMITER_THRESHOLD_DBFS,
            left_label: "",
            right_label: "",
            right_selected: false,
        },
        selector_row(
            AmpSettingId::LimiterAttack,
            "Limiter Attack",
            ro,
            s.limiter_attack.label(),
        ),
        selector_row(
            AmpSettingId::LimiterRelease,
            "Limiter Release",
            ro,
            s.limiter_release.label(),
        ),
        AmpSettingRow {
            id: AmpSettingId::SoftClip,
            label: "Soft-Clipping",
            readonly: ro,
            kind: AmpControlKind::TwoOption,
            value_text: String::new(),
            can_decrease: false,
            can_increase: false,
            left_label: "Off",
            right_label: "On",
            right_selected: s.soft_clip,
        },
    ]
}

/// Command sent from the UI to the background D-Bus worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmpSettingCommand {
    SetListeningProfile(AmpListeningProfile),
    SetVolumeCapDb(i8),
    SetAutoSwitchPolicy(AmpAutoSwitchPolicy),
    SetPowerModeProfile(AmpPowerModeProfile),
    SetLimiterThreshold(i16),
    SetLimiterSlew(AmpLimiterSlew, AmpLimiterSlew),
    SetSoftClip(bool),
    ResetDefaults,
}

/// Applies a stepper/selector step to `snapshot` and returns the D-Bus command to send.
#[must_use]
pub fn apply_amp_step(
    snapshot: &mut AmpSettingsSnapshot,
    id: AmpSettingId,
    dir: i32,
) -> Option<AmpSettingCommand> {
    let step = if dir >= 0 { 1 } else { -1 };
    match id {
        AmpSettingId::ListeningProfile => {
            let next = snapshot.listening_profile.step(dir);
            *snapshot = snapshot.with_profile(next);
            Some(AmpSettingCommand::SetListeningProfile(next))
        }
        AmpSettingId::VolumeCapDb => {
            let next = snapshot
                .volume_cap_db
                .saturating_add(step as i8)
                .clamp(MIN_VOLUME_CAP_DB, MAX_VOLUME_CAP_DB);
            if next == snapshot.volume_cap_db {
                return None;
            }
            snapshot.volume_cap_db = next;
            Some(AmpSettingCommand::SetVolumeCapDb(next))
        }
        AmpSettingId::AutoSwitchPolicy => {
            let next = snapshot.auto_switch_policy.step(dir);
            snapshot.auto_switch_policy = next;
            Some(AmpSettingCommand::SetAutoSwitchPolicy(next))
        }
        AmpSettingId::PowerModeProfile => {
            if snapshot.listening_profile != AmpListeningProfile::Custom {
                return None;
            }
            let next = snapshot.pm_profile.step(dir);
            snapshot.pm_profile = next;
            Some(AmpSettingCommand::SetPowerModeProfile(next))
        }
        AmpSettingId::LimiterThresholdDbfs => {
            if snapshot.listening_profile != AmpListeningProfile::Custom {
                return None;
            }
            let next = snapshot
                .limiter_threshold_dbfs
                .saturating_add(step)
                .clamp(MIN_LIMITER_THRESHOLD_DBFS, MAX_LIMITER_THRESHOLD_DBFS);
            if next == snapshot.limiter_threshold_dbfs {
                return None;
            }
            snapshot.limiter_threshold_dbfs = next;
            Some(AmpSettingCommand::SetLimiterThreshold(next))
        }
        AmpSettingId::LimiterAttack => {
            if snapshot.listening_profile != AmpListeningProfile::Custom {
                return None;
            }
            let next = snapshot.limiter_attack.step(dir);
            snapshot.limiter_attack = next;
            Some(AmpSettingCommand::SetLimiterSlew(
                next,
                snapshot.limiter_release,
            ))
        }
        AmpSettingId::LimiterRelease => {
            if snapshot.listening_profile != AmpListeningProfile::Custom {
                return None;
            }
            let next = snapshot.limiter_release.step(dir);
            snapshot.limiter_release = next;
            Some(AmpSettingCommand::SetLimiterSlew(
                snapshot.limiter_attack,
                next,
            ))
        }
        AmpSettingId::SoftClip => None,
    }
}

/// Applies a two-option toggle to `snapshot` and returns the D-Bus command to send.
#[must_use]
pub fn apply_amp_toggle(
    snapshot: &mut AmpSettingsSnapshot,
    id: AmpSettingId,
    right_selected: bool,
) -> Option<AmpSettingCommand> {
    match id {
        AmpSettingId::SoftClip => {
            if snapshot.listening_profile != AmpListeningProfile::Custom
                || snapshot.soft_clip == right_selected
            {
                return None;
            }
            snapshot.soft_clip = right_selected;
            Some(AmpSettingCommand::SetSoftClip(right_selected))
        }
        _ => None,
    }
}

/// Resets `snapshot` to factory defaults (`Everyday`, `0 dB` cap, `Last Play`) and returns `ResetDefaults`.
#[must_use]
pub fn reset_amp_snapshot(snapshot: &mut AmpSettingsSnapshot) -> AmpSettingCommand {
    *snapshot = AmpSettingsSnapshot::default();
    AmpSettingCommand::ResetDefaults
}

/// Trait abstracting live D-Bus vs. mock amplifier settings transport.
pub trait AmpSettingsBackend: Send + Sync {
    /// Reads the current snapshot from `org.speaker.AudioManager1` and `org.speaker.AudioSources1`.
    ///
    /// # Errors
    /// Returns a descriptive error string on D-Bus failure.
    fn fetch_snapshot(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<AmpSettingsSnapshot, String>> + Send + '_>,
    >;

    /// Applies one [`AmpSettingCommand`] over D-Bus.
    ///
    /// # Errors
    /// Returns a descriptive error string on D-Bus failure.
    fn apply_command(
        &self,
        cmd: AmpSettingCommand,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>>;
}

/// Live system D-Bus backend for Amplifier Settings (reuses a cached system connection).
#[derive(Debug, Default)]
pub struct LiveAmpSettingsBackend {
    conn: tokio::sync::Mutex<Option<Connection>>,
}

impl LiveAmpSettingsBackend {
    /// Creates a new [`LiveAmpSettingsBackend`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    async fn system_connection(&self) -> Result<Connection, String> {
        let mut guard = self.conn.lock().await;
        if let Some(conn) = guard.as_ref()
            && !conn.is_closed()
        {
            return Ok(conn.clone());
        }
        let conn = tokio::time::timeout(DBUS_CALL_TIMEOUT, Connection::system())
            .await
            .map_err(|_elapsed| "system D-Bus connect timed out".to_string())?
            .map_err(|e| format!("system D-Bus connect failed: {e}"))?;
        *guard = Some(conn.clone());
        Ok(conn)
    }
    async fn amp_proxy(conn: &Connection) -> Result<Proxy<'_>, String> {
        Proxy::new(
            conn,
            AUDIO_MANAGER_DEST,
            AUDIO_MANAGER_AMP_PATH,
            AUDIO_MANAGER_IFACE,
        )
        .await
        .map_err(|e| format!("amp D-Bus proxy failed: {e}"))
    }

    async fn sources_proxy(conn: &Connection) -> Result<Proxy<'_>, String> {
        Proxy::new(
            conn,
            AUDIO_MANAGER_DEST,
            AUDIO_SOURCES_PATH,
            AUDIO_SOURCES_IFACE,
        )
        .await
        .map_err(|e| format!("sources D-Bus proxy failed: {e}"))
    }

    async fn get_prop<T>(proxy: &Proxy<'_>, name: &str) -> Result<T, String>
    where
        T: TryFrom<zbus::zvariant::OwnedValue>,
        T::Error: Into<zbus::Error>,
    {
        proxy.get_property(name).await.map_err(|e| e.to_string())
    }

    async fn call_amp<B: serde::Serialize + zbus::zvariant::DynamicType>(
        conn: &Connection,
        method: &str,
        body: &B,
    ) -> Result<(), String> {
        Self::amp_proxy(conn)
            .await?
            .call_method(method, body)
            .await
            .map(|_reply| ())
            .map_err(|e| e.to_string())
    }

    async fn call_sources<B: serde::Serialize + zbus::zvariant::DynamicType>(
        conn: &Connection,
        method: &str,
        body: &B,
    ) -> Result<(), String> {
        Self::sources_proxy(conn)
            .await?
            .call_method(method, body)
            .await
            .map(|_reply| ())
            .map_err(|e| e.to_string())
    }

    /// Fetches the current [`AmpSettingsSnapshot`] over an existing D-Bus [`Connection`].
    ///
    /// # Errors
    /// Returns a descriptive error string on D-Bus failure or invalid property values.
    pub async fn fetch_snapshot_on(conn: &Connection) -> Result<AmpSettingsSnapshot, String> {
        let amp = Self::amp_proxy(conn).await?;

        let fut = async {
            let profile_str: String = Self::get_prop(&amp, "ListeningProfile").await?;
            let volume_cap_raw: i16 = Self::get_prop(&amp, "VolumeCapDb").await?;
            let pm_str: String = Self::get_prop(&amp, "PowerModeProfile").await?;
            let limiter_threshold_dbfs: i16 = Self::get_prop(&amp, "LimiterThresholdDbfs").await?;
            let attack_str: String = Self::get_prop(&amp, "LimiterAttack").await?;
            let release_str: String = Self::get_prop(&amp, "LimiterRelease").await?;
            let soft_clip: bool = Self::get_prop(&amp, "SoftClip").await?;

            // `/org/speaker/sources` is only exported when `dsp_watch_enabled` is true;
            // degrade gracefully to default policy if the sources interface is absent
            // so amplifier settings from `AudioManager1` still load cleanly.
            let auto_switch_policy = match Self::sources_proxy(conn).await {
                Ok(sources) => match Self::get_prop::<String>(&sources, "AutoSwitchPolicy").await {
                    Ok(policy_str) => AmpAutoSwitchPolicy::parse(&policy_str)?,
                    Err(e) => {
                        tracing::debug!(
                            error = %e,
                            "AudioSources1.AutoSwitchPolicy unavailable; using default policy"
                        );
                        AmpAutoSwitchPolicy::default()
                    }
                },
                Err(e) => {
                    tracing::debug!(
                        error = %e,
                        "AudioSources1 proxy unavailable; using default policy"
                    );
                    AmpAutoSwitchPolicy::default()
                }
            };

            #[expect(
                clippy::cast_possible_truncation,
                reason = "clamped to MIN_VOLUME_CAP_DB..=MAX_VOLUME_CAP_DB (-24..=0), fits in i8"
            )]
            let volume_cap_db = volume_cap_raw
                .clamp(i16::from(MIN_VOLUME_CAP_DB), i16::from(MAX_VOLUME_CAP_DB))
                as i8;

            Ok::<AmpSettingsSnapshot, String>(AmpSettingsSnapshot {
                listening_profile: AmpListeningProfile::parse(&profile_str)?,
                volume_cap_db,
                auto_switch_policy,
                pm_profile: AmpPowerModeProfile::parse_allowed(&pm_str)?,
                limiter_threshold_dbfs: limiter_threshold_dbfs
                    .clamp(MIN_LIMITER_THRESHOLD_DBFS, MAX_LIMITER_THRESHOLD_DBFS),
                limiter_attack: AmpLimiterSlew::parse(&attack_str)?,
                limiter_release: AmpLimiterSlew::parse(&release_str)?,
                soft_clip,
            })
        };

        tokio::time::timeout(DBUS_CALL_TIMEOUT, fut)
            .await
            .map_err(|_elapsed| "D-Bus amp settings fetch timed out".to_string())?
    }

    /// Applies one [`AmpSettingCommand`] over an existing D-Bus [`Connection`].
    ///
    /// # Errors
    /// Returns a descriptive error string on D-Bus failure.
    pub async fn apply_command_on(conn: &Connection, cmd: AmpSettingCommand) -> Result<(), String> {
        let fut = async {
            match cmd {
                AmpSettingCommand::SetListeningProfile(p) => {
                    Self::call_amp(conn, "SetListeningProfile", &(p.as_dbus_str(),)).await
                }
                AmpSettingCommand::SetVolumeCapDb(db) => {
                    Self::call_amp(conn, "SetVolumeCapDb", &(i16::from(db),)).await
                }
                AmpSettingCommand::SetAutoSwitchPolicy(policy) => {
                    Self::call_sources(conn, "SetAutoSwitchPolicy", &(policy.as_dbus_str(),)).await
                }
                AmpSettingCommand::SetPowerModeProfile(pm) => {
                    Self::call_amp(conn, "SetPowerModeProfile", &(pm.as_dbus_str(),)).await
                }
                AmpSettingCommand::SetLimiterThreshold(dbfs) => {
                    Self::call_amp(conn, "SetLimiterThresholdDbfs", &(dbfs,)).await
                }
                AmpSettingCommand::SetLimiterSlew(attack, release) => {
                    Self::call_amp(
                        conn,
                        "SetLimiterSlew",
                        &(attack.as_dbus_str(), release.as_dbus_str()),
                    )
                    .await
                }
                AmpSettingCommand::SetSoftClip(enabled) => {
                    Self::call_amp(conn, "SetSoftClip", &(enabled,)).await
                }
                AmpSettingCommand::ResetDefaults => {
                    Self::call_amp(conn, "ResetAmpDefaults", &()).await?;
                    Self::call_sources(
                        conn,
                        "SetAutoSwitchPolicy",
                        &(AmpAutoSwitchPolicy::LastPlay.as_dbus_str(),),
                    )
                    .await
                }
            }
        };

        tokio::time::timeout(DBUS_CALL_TIMEOUT, fut)
            .await
            .map_err(|_elapsed| "D-Bus amp settings command timed out".to_string())?
    }
}

impl AmpSettingsBackend for LiveAmpSettingsBackend {
    fn fetch_snapshot(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<AmpSettingsSnapshot, String>> + Send + '_>,
    > {
        Box::pin(async move {
            let conn = self.system_connection().await?;
            Self::fetch_snapshot_on(&conn).await
        })
    }

    fn apply_command(
        &self,
        cmd: AmpSettingCommand,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async move {
            let conn = self.system_connection().await?;
            Self::apply_command_on(&conn, cmd).await
        })
    }
}

/// In-memory mock backend for host integration tests.
#[derive(Debug, Default)]
pub struct MockAmpSettingsBackend {
    pub state: std::sync::Mutex<AmpSettingsSnapshot>,
    pub commands: std::sync::Mutex<Vec<AmpSettingCommand>>,
}

impl MockAmpSettingsBackend {
    /// Creates a mock backend initialized to `AmpSettingsSnapshot::default()`.
    #[must_use]
    pub fn new(initial: AmpSettingsSnapshot) -> Self {
        Self {
            state: std::sync::Mutex::new(initial),
            commands: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl AmpSettingsBackend for MockAmpSettingsBackend {
    fn fetch_snapshot(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<AmpSettingsSnapshot, String>> + Send + '_>,
    > {
        Box::pin(async {
            Ok(*self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner))
        })
    }

    fn apply_command(
        &self,
        cmd: AmpSettingCommand,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async move {
            self.commands
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(cmd);
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if s.listening_profile != AmpListeningProfile::Custom
                && matches!(
                    cmd,
                    AmpSettingCommand::SetPowerModeProfile(_)
                        | AmpSettingCommand::SetLimiterThreshold(_)
                        | AmpSettingCommand::SetLimiterSlew(_, _)
                        | AmpSettingCommand::SetSoftClip(_)
                )
            {
                return Err("tuning is read-only unless listening profile is 'custom'".into());
            }
            match cmd {
                AmpSettingCommand::SetListeningProfile(p) => *s = s.with_profile(p),
                AmpSettingCommand::SetVolumeCapDb(db) => {
                    if !(MIN_VOLUME_CAP_DB..=MAX_VOLUME_CAP_DB).contains(&db) {
                        return Err(format!("volume_cap_db {db} out of range"));
                    }
                    s.volume_cap_db = db;
                }
                AmpSettingCommand::SetAutoSwitchPolicy(pol) => s.auto_switch_policy = pol,
                AmpSettingCommand::SetPowerModeProfile(pm) => {
                    if !matches!(
                        pm,
                        AmpPowerModeProfile::Pmp0
                            | AmpPowerModeProfile::Pmp2
                            | AmpPowerModeProfile::Pmp4
                    ) {
                        return Err("invalid power mode profile".into());
                    }
                    s.pm_profile = pm;
                }
                AmpSettingCommand::SetLimiterThreshold(dbfs) => {
                    if !(MIN_LIMITER_THRESHOLD_DBFS..=MAX_LIMITER_THRESHOLD_DBFS).contains(&dbfs) {
                        return Err(format!("limiter_threshold_dbfs {dbfs} out of range"));
                    }
                    s.limiter_threshold_dbfs = dbfs;
                }
                AmpSettingCommand::SetLimiterSlew(a, r) => {
                    s.limiter_attack = a;
                    s.limiter_release = r;
                }
                AmpSettingCommand::SetSoftClip(en) => {
                    s.soft_clip = en;
                }
                AmpSettingCommand::ResetDefaults => *s = AmpSettingsSnapshot::default(),
            }
            Ok(())
        })
    }
}
