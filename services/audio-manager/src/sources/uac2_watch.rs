//! Event-driven USB Audio Class 2.0 (UAC2) gadget watcher for `AlsaDirect` sources.
//!
//! Monitors the Linux `u_audio` ALSA control `Capture Rate` (`SNDRV_CTL_EVENT_MASK_VALUE`)
//! alongside `/sys/class/udc/*/state` for defense-in-depth cable-unplug detection on
//! GPIO-powered Raspberry Pi 4 hardware (where permanent internal VBUS prevents hardware
//! disconnect interrupts and instead triggers USB Suspend).

use std::ffi::CString;
use std::path::Path;
use std::time::{Duration, Instant};

use alsa::ctl::{Ctl, ElemId, ElemIface, ElemType, ElemValue};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::sources::registry::SourceId;

/// Default stop-debounce window (`120 ms`) to absorb brief host alternate-setting
/// sample-rate switches (`R1 -> 0 -> R2`) without thrashing `SourceArbiter` or muting.
pub const DEFAULT_STOP_DEBOUNCE: Duration = Duration::from_millis(120);

/// Initial retry backoff when the UAC2 ALSA card is not yet available.
const INITIAL_RETRY_BACKOFF: Duration = Duration::from_millis(500);

/// Maximum retry backoff when waiting for the UAC2 ALSA card.
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(5);

/// Poll cap on `ctl.wait` so `/sys/class/udc/*/state` transitions are observed promptly.
const UDC_POLL_CAP_MS: u32 = 250;

/// Physical/host connection state for a hot-pluggable source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SourceConnection {
    /// Always-available internal pipe (`snd-aloop` sources).
    #[default]
    AlwaysAvailable,
    /// USB host not enumerated or suspended (`state != "configured"`).
    Disconnected,
    /// USB host enumerated (`state == "configured"`), idle or streaming.
    Connected,
}

impl SourceConnection {
    /// Returns the wire `state` string for `org.speaker.AudioSources1.Sources`.
    #[must_use]
    pub const fn wire_state(self, streaming: bool) -> &'static str {
        if streaming {
            "streaming"
        } else {
            match self {
                Self::AlwaysAvailable => "idle",
                Self::Disconnected => "disconnected",
                Self::Connected => "connected",
            }
        }
    }
}

/// Normalized activity/connection event emitted by any source watcher into [`super::SourceManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceWatchEvent {
    /// Host connection state (`AlwaysAvailable` for loopback, `Disconnected`/`Connected` for USB).
    pub connection: SourceConnection,
    /// `true` when an active PCM stream is flowing.
    pub streaming: bool,
    /// Current stream sample rate in Hz (`0` when idle/disconnected).
    pub rate_hz: u32,
    /// Dynamically resolved ALSA capture device (e.g. `hw:2,0`), overriding static config when `Some`.
    pub capture_device: Option<Box<str>>,
}

/// Pure, host-testable state machine for UAC2 gadget activity, rate-switch debouncing,
/// and `CamillaDSP` `Inactive` re-arm recovery.
#[derive(Debug)]
pub struct Uac2WatchState {
    initialized: bool,
    connection: SourceConnection,
    streaming: bool,
    rate_hz: u32,
    pending_stop_since: Option<Instant>,
    saw_zero_dip: bool,
    stop_debounce: Duration,
}

impl Default for Uac2WatchState {
    fn default() -> Self {
        Self::new(DEFAULT_STOP_DEBOUNCE)
    }
}

impl Uac2WatchState {
    /// Creates a new state machine with the given `stop_debounce` window.
    #[must_use]
    pub const fn new(stop_debounce: Duration) -> Self {
        Self {
            initialized: false,
            connection: SourceConnection::Disconnected,
            streaming: false,
            rate_hz: 0,
            pending_stop_since: None,
            saw_zero_dip: false,
            stop_debounce,
        }
    }

    /// Resets the state machine (e.g., on ALSA ctl reopen), returning a `Disconnected`
    /// event if the source was previously `Connected` or `streaming`.
    pub fn reset_on_error(&mut self) -> Option<(SourceWatchEvent, bool)> {
        let was_live = self.initialized
            && (self.connection != SourceConnection::Disconnected
                || self.streaming
                || self.rate_hz != 0);
        self.initialized = true;
        self.connection = SourceConnection::Disconnected;
        self.streaming = false;
        self.rate_hz = 0;
        self.pending_stop_since = None;
        self.saw_zero_dip = false;
        was_live.then_some((
            SourceWatchEvent {
                connection: SourceConnection::Disconnected,
                streaming: false,
                rate_hz: 0,
                capture_device: None,
            },
            true,
        ))
    }

    /// Returns the instant at which an in-flight stop-debounce will expire, if any.
    #[must_use]
    pub fn next_debounce_deadline(&self) -> Option<Instant> {
        self.pending_stop_since.map(|t| t + self.stop_debounce)
    }

    /// Folds one `(udc_configured, capture_rate_hz, now)` reading into a state transition.
    ///
    /// Returns `Some((event, from_event))` whenever [`super::SourceManager`] should be notified.
    pub fn step(
        &mut self,
        udc_configured: bool,
        capture_rate_hz: u32,
        now: Instant,
        from_event: bool,
    ) -> Option<(SourceWatchEvent, bool)> {
        if !udc_configured {
            let changed = !self.initialized
                || self.connection != SourceConnection::Disconnected
                || self.streaming
                || self.rate_hz != 0;
            self.initialized = true;
            self.connection = SourceConnection::Disconnected;
            self.streaming = false;
            self.rate_hz = 0;
            self.pending_stop_since = None;
            self.saw_zero_dip = false;
            return changed.then_some((
                SourceWatchEvent {
                    connection: SourceConnection::Disconnected,
                    streaming: false,
                    rate_hz: 0,
                    capture_device: None,
                },
                from_event,
            ));
        }

        if capture_rate_hz > 0 {
            let recovered_from_dip = self.saw_zero_dip;
            self.pending_stop_since = None;
            self.saw_zero_dip = false;

            let changed = !self.initialized
                || self.connection != SourceConnection::Connected
                || !self.streaming
                || self.rate_hz != capture_rate_hz
                || recovered_from_dip;

            self.initialized = true;
            self.connection = SourceConnection::Connected;
            self.streaming = true;
            self.rate_hz = capture_rate_hz;

            return changed.then_some((
                SourceWatchEvent {
                    connection: SourceConnection::Connected,
                    streaming: true,
                    rate_hz: capture_rate_hz,
                    capture_device: None,
                },
                // Always mark R -> 0 -> R recovery as `from_event = true` so
                // `rate_watch` checks `CamillaDSP` `Inactive` and re-arms immediately.
                from_event || recovered_from_dip,
            ));
        }

        // `udc_configured == true` and `capture_rate_hz == 0`.
        if !self.initialized || self.connection == SourceConnection::Disconnected {
            self.initialized = true;
            self.connection = SourceConnection::Connected;
            self.streaming = false;
            self.rate_hz = 0;
            self.pending_stop_since = None;
            self.saw_zero_dip = false;
            return Some((
                SourceWatchEvent {
                    connection: SourceConnection::Connected,
                    streaming: false,
                    rate_hz: 0,
                    capture_device: None,
                },
                from_event,
            ));
        }

        if self.streaming {
            self.saw_zero_dip = true;
            let since = *self.pending_stop_since.get_or_insert(now);
            if now.duration_since(since) >= self.stop_debounce {
                self.pending_stop_since = None;
                self.saw_zero_dip = false;
                self.streaming = false;
                self.rate_hz = 0;
                return Some((
                    SourceWatchEvent {
                        connection: SourceConnection::Connected,
                        streaming: false,
                        rate_hz: 0,
                        capture_device: None,
                    },
                    from_event,
                ));
            }
        }

        None
    }
}

/// Resolves `(alsa_ctl_name, camilladsp_capture_device)` from `/proc/asound/cards` text.
///
/// Matches the configured ALSA card name first (e.g. `hw:UAC2Gadget,0` -> `UAC2Gadget`),
/// then falls back to any card backed by the `UAC2_Gadget` kernel driver (handling
/// dynamic `PRETTY_HOSTNAME`-derived `function_name` values).
#[must_use]
pub fn resolve_uac2_card_from_proc_cards(
    cards_text: &str,
    configured_device: &str,
) -> Option<(String, String)> {
    let target_short = configured_device
        .trim()
        .strip_prefix("hw:")
        .and_then(|rest| rest.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut fallback_idx: Option<u32> = None;
    for line in cards_text.lines() {
        let trimmed = line.trim_start();
        let Some((idx_str, rest)) = trimmed.split_once('[') else {
            continue;
        };
        let Ok(card_idx) = idx_str.trim().parse::<u32>() else {
            continue;
        };
        let Some((short_name, after_bracket)) = rest.split_once(']') else {
            continue;
        };
        let short_trimmed = short_name.trim();
        if target_short.is_some_and(|t| t == short_trimmed) {
            return Some((format!("hw:{card_idx}"), format!("hw:{card_idx},0")));
        }
        if target_short == Some("UAC2Gadget")
            && fallback_idx.is_none()
            && after_bracket.contains("UAC2_Gadget")
        {
            fallback_idx = Some(card_idx);
        }
    }

    fallback_idx.map(|idx| (format!("hw:{idx}"), format!("hw:{idx},0")))
}

/// Returns `true` if a `/sys/class/udc/*/state` string indicates an active host enumeration.
#[must_use]
pub fn is_udc_state_configured(raw_state: &str) -> bool {
    raw_state.trim() == "configured"
}

/// Returns `true` if `dwc2` debugfs `state` text reports `DSTS` bit 0 (`SUSPSTS = 1`).
///
/// On a 5V-GPIO-powered Raspberry Pi 4, USB-C `VBUS` remains tied to the 5V rail so
/// `/sys/class/udc/fe980000.usb/state` stays `"configured"` after cable unplug; `dwc2`
/// still sets `DSTS.SUSPSTS` (`& 0x1`) when host SOFs stop.
#[must_use]
pub fn is_dwc2_dsts_suspended(debug_state: &str) -> bool {
    for token in debug_state.split(|c: char| c.is_whitespace() || c == ',') {
        if let Some(hex) = token
            .strip_prefix("DSTS=0x")
            .or_else(|| token.strip_prefix("DSTS=0X"))
            && let Ok(dsts) = u32::from_str_radix(hex, 16)
        {
            return (dsts & 0x1) != 0;
        }
    }
    false
}

/// Checks whether any UDC under `udc_root` (typically `/sys/class/udc`) is `"configured"`
/// and not bus-suspended in `dwc2` debugfs (`debug_usb_root`, typically `/sys/kernel/debug/usb`).
#[must_use]
pub fn read_any_udc_configured_with_debug(udc_root: &Path, debug_usb_root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(udc_root) else {
        return false;
    };
    for entry in entries.flatten() {
        let state_path = entry.path().join("state");
        if let Ok(raw) = std::fs::read_to_string(state_path)
            && is_udc_state_configured(&raw)
        {
            let debug_state_path = debug_usb_root.join(entry.file_name()).join("state");
            if let Ok(debug_raw) = std::fs::read_to_string(debug_state_path)
                && is_dwc2_dsts_suspended(&debug_raw)
            {
                continue;
            }
            return true;
        }
    }
    false
}

/// Checks whether any UDC under `udc_root` (typically `/sys/class/udc`) is `"configured"`
/// and not bus-suspended.
#[must_use]
pub fn read_any_udc_configured(udc_root: &Path) -> bool {
    read_any_udc_configured_with_debug(udc_root, Path::new("/sys/kernel/debug/usb"))
}

/// Spawns the background UAC2 ALSA/UDC watcher thread for `source_id`.
#[must_use]
pub fn spawn_uac2_watcher(
    source_id: SourceId,
    configured_device: Box<str>,
    tx: mpsc::Sender<(SourceId, SourceWatchEvent, bool)>,
) -> JoinHandle<()> {
    spawn_uac2_watcher_with_cards_path(
        source_id,
        configured_device,
        Path::new("/proc/asound/cards").into(),
        tx,
    )
}

/// Spawns the background UAC2 watcher against an explicit `/proc/asound/cards` path
/// so host integration tests stay hermetic even on gadget-enabled hardware.
#[must_use]
pub fn spawn_uac2_watcher_with_cards_path(
    source_id: SourceId,
    configured_device: Box<str>,
    proc_cards_path: Box<Path>,
    tx: mpsc::Sender<(SourceId, SourceWatchEvent, bool)>,
) -> JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        uac2_ctl_thread(&source_id, &configured_device, &proc_cards_path, &tx);
    })
}

fn uac2_ctl_thread(
    source_id: &SourceId,
    configured_device: &str,
    proc_cards_path: &Path,
    tx: &mpsc::Sender<(SourceId, SourceWatchEvent, bool)>,
) {
    let mut state = Uac2WatchState::default();
    let mut backoff = INITIAL_RETRY_BACKOFF;
    let udc_root = Path::new("/sys/class/udc");

    while !tx.is_closed() {
        let Some((ctl_name, capture_dev, ctl)) = open_uac2_ctl(configured_device, proc_cards_path)
        else {
            if let Some((evt, from_event)) = state.reset_on_error()
                && tx
                    .blocking_send((source_id.clone(), evt, from_event))
                    .is_err()
            {
                return;
            }
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
            continue;
        };

        info!(
            source = %source_id,
            ctl = %ctl_name,
            capture_device = %capture_dev,
            "Opened UAC2 ALSA control interface"
        );
        if poll_uac2_ctl(source_id, &ctl, &capture_dev, udc_root, &mut state, tx) {
            backoff = INITIAL_RETRY_BACKOFF;
        }
        if let Some((evt, from_event)) = state.reset_on_error()
            && tx
                .blocking_send((source_id.clone(), evt, from_event))
                .is_err()
        {
            return;
        }
        if !tx.is_closed() {
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
        }
    }
}

fn open_uac2_ctl(configured_device: &str, proc_cards_path: &Path) -> Option<(String, String, Ctl)> {
    let cards_text = std::fs::read_to_string(proc_cards_path).ok()?;
    let (ctl_name, capture_dev) =
        resolve_uac2_card_from_proc_cards(&cards_text, configured_device)?;
    let ctl = Ctl::new(&ctl_name, true)
        .inspect_err(|e| debug!(ctl = %ctl_name, error = %e, "Waiting for UAC2 ALSA ctl"))
        .ok()?;
    if let Err(e) = ctl.subscribe_events(true) {
        warn!(ctl = %ctl_name, error = %e, "Failed to subscribe to UAC2 ALSA ctl events");
        return None;
    }
    Some((ctl_name, capture_dev, ctl))
}

/// Outcome of waiting on the UAC2 ALSA control interface.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uac2WaitOutcome {
    /// An ALSA control event arrived.
    Event,
    /// The wait timed out without an ALSA event.
    Timeout,
    /// Waiting on the ALSA control interface failed.
    Failed,
}

/// Computes the next UAC2 poll wait duration in milliseconds from the optional debounce deadline.
#[doc(hidden)]
#[must_use]
pub fn compute_uac2_wait_ms(deadline: Option<Instant>, now: Instant) -> u32 {
    deadline.map_or(UDC_POLL_CAP_MS, |dl| {
        let rem = dl.saturating_duration_since(now).as_millis();
        u32::try_from(rem)
            .unwrap_or(UDC_POLL_CAP_MS)
            .clamp(1, UDC_POLL_CAP_MS)
    })
}

/// Target metadata for [`poll_uac2_loop`].
#[doc(hidden)]
pub struct Uac2PollTarget<'a> {
    /// Logical source identifier.
    pub source_id: &'a SourceId,
    /// ALSA capture device string (e.g. `"hw:UAC2Gadget,0"`).
    pub capture_dev: &'a str,
    /// Sysfs UDC root directory (`/sys/class/udc`).
    pub udc_root: &'a Path,
}

/// Runs the testable UAC2 control poll loop using injected rate-read, wait, and clock closures.
#[doc(hidden)]
pub fn poll_uac2_loop(
    target: &Uac2PollTarget<'_>,
    state: &mut Uac2WatchState,
    tx: &mpsc::Sender<(SourceId, SourceWatchEvent, bool)>,
    mut read_rate: impl FnMut() -> Option<u32>,
    mut wait_ctl: impl FnMut(u32) -> Uac2WaitOutcome,
    mut now_fn: impl FnMut() -> Instant,
) -> bool {
    let mut from_event = false;
    let mut had_success = false;
    while !tx.is_closed() {
        let Some(rate_hz) = read_rate() else {
            warn!(source = %target.source_id, "Failed to read UAC2 Capture Rate; reopening ctl");
            return had_success;
        };
        had_success = true;
        let udc_configured = read_any_udc_configured(target.udc_root);
        let now = now_fn();

        if let Some((mut evt, evt_from_alsa)) = state.step(udc_configured, rate_hz, now, from_event)
        {
            evt.capture_device = Some(Box::from(target.capture_dev));
            if tx
                .blocking_send((target.source_id.clone(), evt, evt_from_alsa))
                .is_err()
            {
                return had_success;
            }
        }

        let wait_ms = compute_uac2_wait_ms(state.next_debounce_deadline(), now_fn());
        match wait_ctl(wait_ms) {
            Uac2WaitOutcome::Event => from_event = true,
            Uac2WaitOutcome::Timeout => from_event = false,
            Uac2WaitOutcome::Failed => return had_success,
        }
    }
    had_success
}

fn poll_uac2_ctl(
    source_id: &SourceId,
    ctl: &Ctl,
    capture_dev: &str,
    udc_root: &Path,
    state: &mut Uac2WatchState,
    tx: &mpsc::Sender<(SourceId, SourceWatchEvent, bool)>,
) -> bool {
    let target = Uac2PollTarget {
        source_id,
        capture_dev,
        udc_root,
    };
    poll_uac2_loop(
        &target,
        state,
        tx,
        || read_capture_rate(ctl),
        |wait_ms| match ctl.wait(Some(wait_ms)) {
            Ok(true) => {
                while let Ok(Some(_)) = ctl.read() {}
                Uac2WaitOutcome::Event
            }
            Ok(false) => Uac2WaitOutcome::Timeout,
            Err(e) => {
                warn!(source = %source_id, error = %e, "UAC2 ALSA ctl wait failed; reopening");
                Uac2WaitOutcome::Failed
            }
        },
        Instant::now,
    )
}

fn read_capture_rate(ctl: &Ctl) -> Option<u32> {
    let c_name = CString::new("Capture Rate").ok()?;
    let mut id = ElemId::new(ElemIface::PCM);
    id.set_device(0);
    id.set_subdevice(0);
    id.set_name(&c_name);

    let mut val = ElemValue::new(ElemType::Integer).ok()?;
    val.set_id(&id);
    ctl.elem_read(&mut val).ok()?;
    val.get_integer(0).and_then(|v| u32::try_from(v).ok())
}
