//! Bidirectional UAC2 Feature Unit ↔ Amp volume & mute sync gated on `ActiveSource`.
//!
//! Mirrors [`super::mpd_volume_sync`] for Linux `usb_f_uac2` (`PCM Capture Volume` and
//! `PCM Capture Switch` ALSA mixer controls created by `u_audio.c` when
//! `c_volume_present=1` / `c_mute_present=1`):
//! - **UAC2 → Amp**: when the USB source is `ActiveSource` (and outside settle
//!   windows), host volume/mute changes forward to `AmpController` (`SetLevel` /
//!   `SetMute`) and emit D-Bus `PropertiesChanged`.
//! - **Amp → UAC2**: when the USB source is `ActiveSource` (on `false -> true`
//!   switch-in and on local amp level/mute changes), writes `PCM Capture Volume` /
//!   `PCM Capture Switch` so `u_audio` notifies the USB host over `ep_int_desc`.

use std::ffi::CString;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use alsa::ctl::{Ctl, ElemId, ElemIface, ElemType, ElemValue};
use alsa::hctl::HCtl;
use alsa::mixer::{Mixer, SelemId};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tracing::{debug, info, warn};
use zbus::Connection;

use crate::amp_controller::{AmpCommand, AmpCommandKind};
use crate::dbus_api::AudioManagerInterface;
use crate::sources::dbus_sources::AudioSourcesSnapshot;
use crate::sources::registry::SourceId;
use crate::sources::uac2_watch::resolve_uac2_card_from_proc_cards;

/// Grace window after switching to the USB source during which incoming UAC2 mixer
/// events are suppressed while Amp → UAC2 reconciliation settles.
pub const FRESH_UAC2_SOURCE_SETTLE: Duration = Duration::from_secs(2);

/// Short settle window after pushing amp volume/mute to UAC2 so echoed ALSA mixer
/// notifications do not bounce the amp backwards.
pub const UAC2_PUSH_ECHO_SETTLE: Duration = Duration::from_millis(350);

const INITIAL_RETRY_BACKOFF: Duration = Duration::from_millis(500);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(5);
const MIXER_WAIT_MS: u32 = 500;

/// Snapshot of UAC2 `PCM Capture Volume` and `PCM Capture Switch` mixer controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Uac2MixerReading {
    /// Current `PCM Capture Volume` integer step.
    pub volume_step: i32,
    /// Minimum `PCM Capture Volume` step (e.g. `0`).
    pub min_step: i32,
    /// Maximum `PCM Capture Volume` step (e.g. `120`).
    pub max_step: i32,
    /// `true` when `PCM Capture Switch` is muted (`0`), `false` when unmuted (`1`).
    pub muted: bool,
}

impl Uac2MixerReading {
    /// Converts `volume_step` in `[min_step..=max_step]` to `0..=100` percent.
    #[must_use]
    pub fn level_percent(self) -> u8 {
        alsa_step_to_percent(self.volume_step, self.min_step, self.max_step)
    }
}

/// Maps an ALSA integer mixer step in `[min_step..=max_step]` to `0..=100` percent.
#[must_use]
pub fn alsa_step_to_percent(step: i32, min_step: i32, max_step: i32) -> u8 {
    let span = i64::from(max_step) - i64::from(min_step);
    if span <= 0 {
        return 100;
    }
    let clamped = i64::from(step.clamp(min_step, max_step)) - i64::from(min_step);
    let pct = (clamped * 100 + span / 2) / span;
    u8::try_from(pct.clamp(0, 100)).unwrap_or(100)
}

/// Maps `0..=100` percent to an ALSA integer mixer step in `[min_step..=max_step]`.
#[must_use]
pub fn percent_to_alsa_step(percent: u8, min_step: i32, max_step: i32) -> i32 {
    let span = i64::from(max_step) - i64::from(min_step);
    if span <= 0 {
        return min_step;
    }
    let p = i64::from(percent.min(100));
    let offset = (p * span + 50) / 100;
    i32::try_from(i64::from(min_step) + offset).unwrap_or(max_step)
}

/// Pure, host-testable state machine for UAC2 ↔ Amp volume & mute sync.
#[derive(Debug)]
pub struct Uac2VolumeSyncState {
    source_active: bool,
    suppressed_until: Option<Instant>,
    last_level: Option<u8>,
    last_muted: Option<bool>,
}

impl Default for Uac2VolumeSyncState {
    fn default() -> Self {
        Self::new()
    }
}

impl Uac2VolumeSyncState {
    /// Creates an inactive sync state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            source_active: false,
            suppressed_until: None,
            last_level: None,
            last_muted: None,
        }
    }

    /// Returns whether the USB source is currently `ActiveSource`.
    #[must_use]
    pub const fn source_active(&self) -> bool {
        self.source_active
    }

    /// Updates `source_active`; returns `true` on `false -> true` switch-in.
    pub fn set_source_active(&mut self, active: bool, now: Instant) -> bool {
        let switched_in = !self.source_active && active;
        self.source_active = active;
        if switched_in {
            self.last_level = None;
            self.last_muted = None;
            self.suppressed_until = Some(now + FRESH_UAC2_SOURCE_SETTLE);
        } else if !active {
            self.suppressed_until = None;
            self.last_level = None;
            self.last_muted = None;
        }
        switched_in
    }

    /// Returns `true` when `uac2_percent` should be forwarded to `AmpController`.
    #[must_use]
    pub fn should_forward_level(&self, uac2_percent: u8, now: Instant) -> bool {
        self.source_active
            && !self.suppressed_until.is_some_and(|until| now < until)
            && self.last_level != Some(uac2_percent.min(100))
    }

    /// Records a successfully applied UAC2 → Amp `SetLevel`.
    pub fn record_forward_level(&mut self, percent: u8) {
        self.last_level = Some(percent.min(100));
    }

    /// Returns `true` when `uac2_muted` should be forwarded to `AmpController`.
    #[must_use]
    pub fn should_forward_mute(&self, uac2_muted: bool, now: Instant) -> bool {
        self.source_active
            && !self.suppressed_until.is_some_and(|until| now < until)
            && self.last_muted != Some(uac2_muted)
    }

    /// Records a successfully applied UAC2 → Amp `SetMute`.
    pub fn record_forward_mute(&mut self, muted: bool) {
        self.last_muted = Some(muted);
    }

    /// Returns `true` when `amp_percent` should be pushed to the UAC2 mixer.
    #[must_use]
    pub fn should_push_level(&self, amp_percent: u8) -> bool {
        self.source_active && self.last_level != Some(amp_percent.min(100))
    }

    /// Records a successfully pushed Amp → UAC2 volume and extends echo suppression.
    pub fn record_reverse_level(&mut self, percent: u8, now: Instant) {
        self.last_level = Some(percent.min(100));
        self.extend_echo_suppression(now);
    }

    /// Returns `true` when `amp_muted` should be pushed to the UAC2 mixer.
    #[must_use]
    pub fn should_push_mute(&self, amp_muted: bool) -> bool {
        self.source_active && self.last_muted != Some(amp_muted)
    }

    /// Records a successfully pushed Amp → UAC2 mute and extends echo suppression.
    pub fn record_reverse_mute(&mut self, muted: bool, now: Instant) {
        self.last_muted = Some(muted);
        self.extend_echo_suppression(now);
    }

    fn extend_echo_suppression(&mut self, now: Instant) {
        let until = now + UAC2_PUSH_ECHO_SETTLE;
        self.suppressed_until = Some(match self.suppressed_until {
            Some(existing) if existing > until => existing,
            _ => until,
        });
    }
}

/// Async writer seam for UAC2 ALSA mixer controls (`PCM Capture Volume` / `PCM Capture Switch`).
pub trait Uac2MixerWriter: Send + Sync {
    /// Writes `level_percent` (`0..=100`) and `muted` to the UAC2 ALSA mixer controls.
    fn write_mixer(
        &self,
        level_percent: Option<u8>,
        muted: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>>;
}

struct AlsaUac2MixerWriter {
    configured_device: Box<str>,
}

impl Uac2MixerWriter for AlsaUac2MixerWriter {
    fn write_mixer(
        &self,
        level_percent: Option<u8>,
        muted: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        let configured = self.configured_device.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                write_uac2_mixer_sync(&configured, level_percent, muted)
            })
            .await
            .map_err(|e| format!("uac2 mixer write task failed: {e}"))?
        })
    }
}

/// Runs bidirectional UAC2 ↔ Amp volume and mute sync for `source_id`.
pub async fn run_uac2_volume_sync(
    source_id: SourceId,
    configured_device: Box<str>,
    source_snapshot: AudioSourcesSnapshot,
    amp_cmd_tx: mpsc::Sender<AmpCommand>,
    amp_level_rx: watch::Receiver<u8>,
    amp_muted_rx: watch::Receiver<bool>,
    dbus_conn: Option<Connection>,
) {
    let (mixer_tx, mixer_rx) = mpsc::channel(32);
    let dev_for_thread = configured_device.clone();
    let ctl_handle = tokio::task::spawn_blocking(move || {
        uac2_mixer_ctl_thread(&dev_for_thread, &mixer_tx);
    });
    let writer = AlsaUac2MixerWriter { configured_device };
    run_uac2_volume_sync_with_writer(
        source_id,
        source_snapshot,
        amp_cmd_tx,
        amp_level_rx,
        amp_muted_rx,
        mixer_rx,
        &writer,
        dbus_conn,
    )
    .await;
    if let Err(join_err) = ctl_handle.await
        && join_err.is_panic()
    {
        std::panic::resume_unwind(join_err.into_panic());
    }
}

/// Runs the UAC2 ↔ Amp sync loop against injected mixer events and [`Uac2MixerWriter`].
#[expect(
    clippy::too_many_arguments,
    reason = "explicit injected channels keep host tests self-contained"
)]
pub async fn run_uac2_volume_sync_with_writer(
    source_id: SourceId,
    source_snapshot: AudioSourcesSnapshot,
    amp_cmd_tx: mpsc::Sender<AmpCommand>,
    mut amp_level_rx: watch::Receiver<u8>,
    mut amp_muted_rx: watch::Receiver<bool>,
    mut mixer_rx: mpsc::Receiver<Uac2MixerReading>,
    writer: &dyn Uac2MixerWriter,
    dbus_conn: Option<Connection>,
) {
    let mut active_rx = source_snapshot.subscribe_active();
    let mut state = Uac2VolumeSyncState::new();

    let initially_active = active_rx.borrow_and_update().as_ref() == Some(&source_id);
    if state.set_source_active(initially_active, Instant::now()) {
        let level = *amp_level_rx.borrow_and_update();
        let muted = *amp_muted_rx.borrow_and_update();
        push_amp_to_uac2(&source_id, writer, &mut state, Some(level), Some(muted)).await;
    }

    loop {
        tokio::select! {
            res = active_rx.changed() => {
                if res.is_err() {
                    debug!(source = %source_id, "ActiveSource channel closed; stopping UAC2 volume sync");
                    break;
                }
                let is_active = active_rx.borrow_and_update().as_ref() == Some(&source_id);
                if state.set_source_active(is_active, Instant::now()) {
                    let level = *amp_level_rx.borrow_and_update();
                    let muted = *amp_muted_rx.borrow_and_update();
                    push_amp_to_uac2(&source_id, writer, &mut state, Some(level), Some(muted)).await;
                }
            }
            res = amp_level_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let level = *amp_level_rx.borrow_and_update();
                if state.should_push_level(level) {
                    push_amp_to_uac2(&source_id, writer, &mut state, Some(level), None).await;
                }
            }
            res = amp_muted_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let muted = *amp_muted_rx.borrow_and_update();
                if state.should_push_mute(muted) {
                    push_amp_to_uac2(&source_id, writer, &mut state, None, Some(muted)).await;
                }
            }
            maybe_reading = mixer_rx.recv() => {
                let Some(reading) = maybe_reading else {
                    debug!(source = %source_id, "UAC2 mixer channel closed; stopping UAC2 volume sync");
                    break;
                };
                let now = Instant::now();
                let uac2_percent = reading.level_percent();
                if state.should_forward_level(uac2_percent, now)
                    && send_amp_level(&amp_cmd_tx, uac2_percent, dbus_conn.as_ref()).await
                {
                    state.record_forward_level(uac2_percent);
                    info!(source = %source_id, percent = uac2_percent, "Synced UAC2 host volume -> Amp");
                }
                if state.should_forward_mute(reading.muted, now)
                    && send_amp_mute(&amp_cmd_tx, reading.muted, dbus_conn.as_ref()).await
                {
                    state.record_forward_mute(reading.muted);
                    info!(source = %source_id, muted = reading.muted, "Synced UAC2 host mute -> Amp");
                }
            }
        }
    }
}

async fn push_amp_to_uac2(
    source_id: &SourceId,
    writer: &dyn Uac2MixerWriter,
    state: &mut Uac2VolumeSyncState,
    level_percent: Option<u8>,
    muted: Option<bool>,
) {
    if let Err(e) = writer.write_mixer(level_percent, muted).await {
        debug!(source = %source_id, ?level_percent, ?muted, error = %e, "Failed to push amp state to UAC2 mixer");
        return;
    }
    let now = Instant::now();
    if let Some(level) = level_percent {
        state.record_reverse_level(level, now);
    }
    if let Some(m) = muted {
        state.record_reverse_mute(m, now);
    }
    debug!(source = %source_id, ?level_percent, ?muted, "Synced Amp -> UAC2 mixer");
}

async fn send_amp_level(
    amp_cmd_tx: &mpsc::Sender<AmpCommand>,
    percent: u8,
    dbus_conn: Option<&Connection>,
) -> bool {
    let (reply_tx, reply_rx) = oneshot::channel();
    if amp_cmd_tx
        .send(AmpCommand {
            kind: AmpCommandKind::SetLevel(percent),
            reply: Some(reply_tx),
        })
        .await
        .is_err()
    {
        return false;
    }
    match reply_rx.await {
        Ok(Ok(())) => {
            if let Some(conn) = dbus_conn
                && let Ok(iface_ref) = conn
                    .object_server()
                    .interface::<_, AudioManagerInterface>("/org/speaker/amp")
                    .await
                && let Err(e) = iface_ref
                    .get()
                    .await
                    .level_changed(iface_ref.signal_emitter())
                    .await
            {
                warn!(error = %e, "Failed to emit Level PropertiesChanged after UAC2 sync");
            }
            true
        }
        Ok(Err(e)) => {
            warn!(percent, error = %e, "Amp rejected UAC2 SetLevel");
            false
        }
        Err(_) => false,
    }
}

async fn send_amp_mute(
    amp_cmd_tx: &mpsc::Sender<AmpCommand>,
    muted: bool,
    dbus_conn: Option<&Connection>,
) -> bool {
    let (reply_tx, reply_rx) = oneshot::channel();
    if amp_cmd_tx
        .send(AmpCommand {
            kind: AmpCommandKind::SetMute(muted),
            reply: Some(reply_tx),
        })
        .await
        .is_err()
    {
        return false;
    }
    match reply_rx.await {
        Ok(Ok(())) => {
            if let Some(conn) = dbus_conn
                && let Ok(iface_ref) = conn
                    .object_server()
                    .interface::<_, AudioManagerInterface>("/org/speaker/amp")
                    .await
                && let Err(e) = iface_ref
                    .get()
                    .await
                    .muted_changed(iface_ref.signal_emitter())
                    .await
            {
                warn!(error = %e, "Failed to emit Muted PropertiesChanged after UAC2 sync");
            }
            true
        }
        Ok(Err(e)) => {
            warn!(muted, error = %e, "Amp rejected UAC2 SetMute");
            false
        }
        Err(_) => false,
    }
}

fn uac2_mixer_ctl_thread(configured_device: &str, tx: &mpsc::Sender<Uac2MixerReading>) {
    let mut backoff = INITIAL_RETRY_BACKOFF;
    while !tx.is_closed() {
        let Some((ctl_name, ctl, min_step, max_step)) = open_uac2_mixer_ctl(configured_device)
        else {
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
            continue;
        };
        backoff = INITIAL_RETRY_BACKOFF;
        debug!(ctl = %ctl_name, min_step, max_step, "Opened UAC2 ALSA mixer control interface");
        poll_uac2_mixer(&ctl, min_step, max_step, tx);
    }
}

fn read_elem_bounds(ctl_name: &str, elem_id: &ElemId) -> Option<(i32, i32, u32)> {
    let hctl = HCtl::new(ctl_name, false).ok()?;
    hctl.load().ok()?;
    let elem = hctl.find_elem(elem_id)?;
    let info = elem.info().ok()?;
    let count = info.get_count().max(1);

    let (min, max) = Mixer::new(ctl_name, false)
        .ok()
        .and_then(|mixer| {
            let selem = mixer.find_selem(&SelemId::new("PCM", 0))?;
            let (lo, hi) = selem.get_capture_volume_range();
            Some((
                i32::try_from(lo).unwrap_or(0),
                i32::try_from(hi).unwrap_or(120),
            ))
        })
        .unwrap_or((0, 120));

    Some((min, max, count))
}

fn open_uac2_mixer_ctl(configured_device: &str) -> Option<(String, Ctl, i32, i32)> {
    let cards_text = std::fs::read_to_string("/proc/asound/cards").ok()?;
    let (ctl_name, _) = resolve_uac2_card_from_proc_cards(&cards_text, configured_device)?;
    let vol_id = mixer_elem_id("PCM Capture Volume")?;
    let (min_step, max_step, _) = read_elem_bounds(&ctl_name, &vol_id)?;
    let ctl = Ctl::new(&ctl_name, true).ok()?;
    if ctl.subscribe_events(true).is_err() {
        return None;
    }
    Some((ctl_name, ctl, min_step, max_step))
}

fn poll_uac2_mixer(ctl: &Ctl, min_step: i32, max_step: i32, tx: &mpsc::Sender<Uac2MixerReading>) {
    let mut prev: Option<Uac2MixerReading> = None;
    while !tx.is_closed() {
        if let Some(reading) = read_uac2_mixer_state(ctl, min_step, max_step)
            && prev != Some(reading)
        {
            if tx.blocking_send(reading).is_err() {
                return;
            }
            prev = Some(reading);
        }
        match ctl.wait(Some(MIXER_WAIT_MS)) {
            Ok(true) => while let Ok(Some(_)) = ctl.read() {},
            Ok(false) => {}
            Err(e) => {
                debug!(error = %e, "UAC2 mixer ctl wait failed; reopening");
                return;
            }
        }
    }
}

fn mixer_elem_id(name: &str) -> Option<ElemId> {
    let c_name = CString::new(name).ok()?;
    let mut id = ElemId::new(ElemIface::Mixer);
    id.set_name(&c_name);
    Some(id)
}

fn read_uac2_mixer_state(ctl: &Ctl, min_step: i32, max_step: i32) -> Option<Uac2MixerReading> {
    let vol_id = mixer_elem_id("PCM Capture Volume")?;
    let mut vol_val = ElemValue::new(ElemType::Integer).ok()?;
    vol_val.set_id(&vol_id);
    ctl.elem_read(&mut vol_val).ok()?;
    let volume_step = vol_val.get_integer(0)?;

    let mut muted = false;
    if let Some(sw_id) = mixer_elem_id("PCM Capture Switch")
        && let Ok(mut sw_val) = ElemValue::new(ElemType::Boolean)
    {
        sw_val.set_id(&sw_id);
        if ctl.elem_read(&mut sw_val).is_ok() {
            muted = !sw_val.get_boolean(0).unwrap_or(true);
        }
    }

    Some(Uac2MixerReading {
        volume_step,
        min_step,
        max_step,
        muted,
    })
}

fn write_uac2_mixer_sync(
    configured_device: &str,
    level_percent: Option<u8>,
    muted: Option<bool>,
) -> Result<(), String> {
    let cards_text = std::fs::read_to_string("/proc/asound/cards")
        .map_err(|e| format!("failed to read /proc/asound/cards: {e}"))?;
    let (ctl_name, _) = resolve_uac2_card_from_proc_cards(&cards_text, configured_device)
        .ok_or_else(|| "UAC2 ALSA card not found".to_owned())?;
    let ctl = Ctl::new(&ctl_name, false).map_err(|e| format!("Ctl::new({ctl_name}): {e}"))?;

    if let Some(percent) = level_percent {
        let vol_id = mixer_elem_id("PCM Capture Volume")
            .ok_or_else(|| "invalid PCM Capture Volume elem id".to_owned())?;
        let (min_step, max_step, count) = read_elem_bounds(&ctl_name, &vol_id)
            .ok_or_else(|| "PCM Capture Volume control not present".to_owned())?;
        let step = percent_to_alsa_step(percent, min_step, max_step);
        let mut val =
            ElemValue::new(ElemType::Integer).map_err(|e| format!("ElemValue(Integer): {e}"))?;
        val.set_id(&vol_id);
        for idx in 0..count {
            let _ = val.set_integer(idx, step);
        }
        ctl.elem_write(&val)
            .map_err(|e| format!("elem_write(PCM Capture Volume): {e}"))?;
    }

    if let Some(is_muted) = muted {
        let sw_id = mixer_elem_id("PCM Capture Switch")
            .ok_or_else(|| "invalid PCM Capture Switch elem id".to_owned())?;
        if let Some((_, _, count)) = read_elem_bounds(&ctl_name, &sw_id) {
            let mut val = ElemValue::new(ElemType::Boolean)
                .map_err(|e| format!("ElemValue(Boolean): {e}"))?;
            val.set_id(&sw_id);
            for idx in 0..count {
                let _ = val.set_boolean(idx, !is_muted);
            }
            ctl.elem_write(&val)
                .map_err(|e| format!("elem_write(PCM Capture Switch): {e}"))?;
        }
    }

    Ok(())
}
