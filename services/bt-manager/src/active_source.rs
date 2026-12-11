//! Active Bluetooth audio source arbiter (`org.speaker.Bluetooth`).
//!
//! `bluealsa-aplay --single-audio` enforces first-play-wins on the ALSA output
//! but does not announce which device won, and its built-in AVRCP `Pause`
//! hardcodes `.../player0` (which fails on `BlueZ` 5.88's `.../avrcp/player0`).
//! This module mirrors the same first-play-wins rule from `org.bluealsa`
//! signals, pauses any shut-out device using its real `MediaPlayer1` path,
//! and publishes `ActiveDevice` on the system D-Bus for `volume_sync`,
//! `cover_provider`, and `screen-manager`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt as _;
use speaker_bluetooth::connection::{DbusClient, ManagedObjects};
use speaker_bluetooth::{
    ACTIVE_SOURCE_DBUS_NAME, ACTIVE_SOURCE_OBJECT_PATH, BluetoothDevice, BtAddress,
    device_address_from_path, format_active_device,
};
use tokio::sync::watch;
use zbus::fdo::ObjectManagerProxy;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};

const PROPS_QUEUE: usize = 256;
const IFACE_QUEUE: usize = 64;
const RECONNECT_BACKOFF_BASE: Duration = Duration::from_millis(500);
const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// PDF `settle_deadline_s`: how long to wait for the phone to close its own
/// A2DP writer (`AVDTP_SUSPEND`) before parking a lingering writer.
const SETTLE_DEADLINE: Duration = Duration::from_secs(6);

/// PDF `T_retry`: delay before the single AVRCP `Pause` retry, sent only if the
/// player is still reporting `playing` and the handoff epoch is unchanged.
const PAUSE_RETRY_DELAY: Duration = Duration::from_millis(1000);

/// PDF `T_resume_debounce`: how long a `paused|stopped -> playing` status must
/// hold before it is treated as a genuine resume (filters transient flaps).
const RESUME_DEBOUNCE: Duration = Duration::from_millis(200);

/// The four Bluetooth handoff states from the PDF state machine.
///
/// `Active` is the only state that owns the audio slot. `Draining`, `Idle`, and
/// `ParkedRunning` are all "Bluetooth is not the active source": the reconciler
/// inhibits recovery in all three, and only a genuine resume edge promotes back
/// to `Active`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BtHandoffState {
    /// A Bluetooth device is the active source and streaming.
    Active,
    /// AVRCP `Pause` was sent; waiting for the phone to close its writer.
    Draining,
    /// The phone closed its writer; connected but idle.
    #[default]
    Idle,
    /// Settle deadline expired with the writer still `Running`; parked.
    ParkedRunning,
}

/// Pure outcome of one arbiter state transition.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ArbiterOutcome {
    /// `Some(new_active)` when the active device changed.
    pub active_changed: Option<Option<BtAddress>>,
    /// `Some(addr)` when a shut-out device should be sent `MediaPlayer1.Pause`.
    pub pause_device: Option<BtAddress>,
}

#[derive(Debug, Clone)]
struct PcmEntry {
    address: BtAddress,
    running: bool,
    delay_seq: u64,
}

/// Pure, host-testable state machine for single-active-source arbitration with
/// the PDF's four-state Bluetooth handoff (`BT_ACTIVE` / `BT_DRAINING` /
/// `BT_IDLE` / `BT_PARKED_RUNNING`).
///
/// The handoff state itself is owned by [`SharedActiveSource`] (single source of
/// truth); this state machine delegates all handoff reads/writes to it so the
/// D-Bus `PauseActive` handler and the run loop cannot diverge.
#[derive(Debug, Default)]
pub struct ActiveSourceState {
    pcms: HashMap<Box<str>, PcmEntry>,
    paused_shutout: HashSet<BtAddress>,
    player_playing: HashMap<BtAddress, bool>,
    /// Single owner of the active device and handoff state machine (shared with
    /// the D-Bus layer).
    shared: SharedActiveSource,
    seq: u64,
}

impl ActiveSourceState {
    /// Creates an empty arbiter state with its own private handoff owner.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an arbiter state that shares its handoff state with `shared`.
    #[must_use]
    pub fn with_shared(shared: SharedActiveSource) -> Self {
        Self {
            shared,
            ..Self::default()
        }
    }

    /// Returns the currently active device, if any.
    #[must_use]
    pub fn active(&self) -> Option<BtAddress> {
        self.shared.get()
    }

    /// Returns the current handoff state.
    #[must_use]
    pub fn handoff(&self) -> BtHandoffState {
        self.shared.handoff()
    }

    /// Seeds state from an initial snapshot of `(pcm_path, running)` pairs.
    ///
    /// If multiple A2DP PCMs are already running at startup (e.g. `bt-manager`
    /// restarted mid-stream), picks the first running one deterministically
    /// (sorted by path) and logs a warning because `bluealsa-aplay` does not
    /// expose which worker holds the slot.
    pub fn seed<'a>(
        &mut self,
        entries: impl IntoIterator<Item = (&'a str, bool)>,
    ) -> ArbiterOutcome {
        self.seed_with_players(entries, std::iter::empty())
    }

    /// Seeds state from `(pcm_path, running)` pairs and initial `MediaPlayer1`
    /// playing states `(address, playing)` so a paused device with a lingering
    /// A2DP PCM is not falsely promoted on restart.
    pub fn seed_with_players<'a>(
        &mut self,
        entries: impl IntoIterator<Item = (&'a str, bool)>,
        player_states: impl IntoIterator<Item = (BtAddress, bool)>,
    ) -> ArbiterOutcome {
        let prev = self.shared.get();
        self.pcms.clear();
        self.paused_shutout.clear();
        self.player_playing.clear();
        for (addr, playing) in player_states {
            self.player_playing.insert(addr, playing);
        }
        self.shared.mark_idle();
        self.shared.set(None);

        let mut running_addrs: Vec<(&str, BtAddress)> = Vec::new();
        for (path, running) in entries {
            if !speaker_bluetooth::transport::is_a2dp_pcm_path(path) {
                continue;
            }
            let Some(address) = device_address_from_path(path) else {
                continue;
            };
            self.pcms.insert(
                Box::from(path),
                PcmEntry {
                    address,
                    running,
                    delay_seq: 0,
                },
            );
            if running && self.player_playing.get(&address) != Some(&false) {
                running_addrs.push((path, address));
            }
        }

        if running_addrs.len() > 1 {
            running_addrs.sort_unstable_by_key(|(path, _)| *path);
            tracing::warn!(
                running_count = running_addrs.len(),
                chosen = %running_addrs[0].1,
                "Multiple A2DP PCMs already running on arbiter seed; picking first"
            );
        }
        self.shared
            .set(running_addrs.first().map(|(_, addr)| *addr));
        if self.shared.get().is_some() {
            self.shared.mark_active();
        }

        let active_changed = (self.shared.get() != prev).then_some(self.shared.get());
        let pause_device = running_addrs
            .iter()
            .map(|(_, addr)| *addr)
            .find(|addr| Some(*addr) != self.shared.get());
        if let Some(addr) = pause_device {
            self.paused_shutout.insert(addr);
        }
        ArbiterOutcome {
            active_changed,
            pause_device,
        }
    }

    /// Records the known AVRCP `MediaPlayer1.Status` (`playing` vs paused/stopped)
    /// for `device` **without** triggering the resume promotion.
    ///
    /// The run loop uses this to record a `paused|stopped -> playing` edge the
    /// moment it arrives, so a concurrent PCM transition on another device sees
    /// the up-to-date status during the debounce window (otherwise a resuming
    /// handoff device could be mistaken for paused and lose the slot).
    pub fn note_player_status(&mut self, device: BtAddress, playing: bool) {
        self.player_playing.insert(device, playing);
    }

    /// Returns whether any A2DP PCM entry (running or not) exists for `address`.
    ///
    /// Used to re-validate a debounced resume: a device that disconnected during
    /// the debounce window has no PCM entry and must not be promoted.
    #[must_use]
    pub fn has_pcm(&self, address: BtAddress) -> bool {
        self.pcms.values().any(|e| e.address == address)
    }

    /// Handles a decoded `MediaPlayer1.Status` event, managing the handoff
    /// resume debounce (`pending_resume`) and returning an [`ArbiterOutcome`]
    /// when immediate state transition is required.
    pub fn handle_player_status_event(
        &mut self,
        addr: BtAddress,
        playing: bool,
        now: tokio::time::Instant,
        pending_resume: &mut Option<(BtAddress, tokio::time::Instant)>,
    ) -> Option<ArbiterOutcome> {
        let is_handoff_resume = playing
            && self.shared.handoff_device() == Some(addr)
            && matches!(
                self.shared.handoff(),
                BtHandoffState::Draining | BtHandoffState::ParkedRunning
            );
        if is_handoff_resume {
            // Record the playing status immediately so a concurrent PCM
            // transition on another device does not mistake this resuming
            // device for paused; only the promotion is debounced.
            self.note_player_status(addr, true);
            if pending_resume.is_none_or(|(d, _)| d != addr) {
                *pending_resume = Some((addr, now + RESUME_DEBOUNCE));
            }
            None
        } else {
            if !playing && pending_resume.is_some_and(|(d, _)| d == addr) {
                *pending_resume = None;
            }
            Some(self.on_player_status_changed(addr, playing))
        }
    }

    /// Updates the known AVRCP `MediaPlayer1.Status` (`playing` vs paused/stopped)
    /// for `device`.
    ///
    /// A `paused`/`stopped` -> `playing` transition is the PDF resume trigger:
    /// it re-arms a parked/draining device and promotes it back to `Active`
    /// (cancelling any in-flight handoff for that device).
    ///
    /// Always reports `active_changed: Some(Some(device))` on a genuine resume,
    /// even when the device was already the recorded active source: the DSP route
    /// was switched to MPD during the handoff, so audio-manager needs the signal
    /// to reclaim the route and pause MPD. (Callers debounce the raw status edge.)
    pub fn on_player_status_changed(&mut self, device: BtAddress, playing: bool) -> ArbiterOutcome {
        self.player_playing.insert(device, playing);
        if !playing {
            return ArbiterOutcome::default();
        }
        // Genuine resume: clear the shut-out mark so the device may re-acquire.
        self.paused_shutout.remove(&device);
        // Resume trigger (single owner: SharedActiveSource): promote a
        // parked/draining device back to Active, cancelling the handoff.
        if self.shared.on_resume(device) {
            tracing::info!(device = %device, "Parked Bluetooth source resumed; promoted to active");
            return ArbiterOutcome {
                active_changed: Some(Some(device)),
                pause_device: None,
            };
        }
        // BT_IDLE: a `paused|stopped -> playing` edge while the writer is already
        // running is a genuine play intent. (The bare PCM reopen that happened
        // earlier was ignored by `apply_running_transition`, so this Status edge
        // is what actually re-acquires the slot.)
        if self.shared.handoff() == BtHandoffState::Idle
            && self.has_running_pcm(device)
            && self.shared.get() != Some(device)
        {
            self.shared.set(Some(device));
            self.shared.mark_active();
            tracing::info!(device = %device, "Idle Bluetooth source resumed (Status playing); promoted to active");
            return ArbiterOutcome {
                active_changed: Some(Some(device)),
                pause_device: None,
            };
        }
        ArbiterOutcome::default()
    }

    /// Handles a new A2DP PCM appearing (`InterfacesAdded`).
    pub fn on_pcm_added(&mut self, path: &str, running: bool) -> ArbiterOutcome {
        if !speaker_bluetooth::transport::is_a2dp_pcm_path(path) {
            return ArbiterOutcome::default();
        }
        let Some(address) = device_address_from_path(path) else {
            return ArbiterOutcome::default();
        };
        self.pcms.insert(
            Box::from(path),
            PcmEntry {
                address,
                running,
                delay_seq: 0,
            },
        );
        self.apply_running_transition(address, running)
    }

    /// Handles a `PropertiesChanged` update for `Running` on a PCM path.
    pub fn on_pcm_running_changed(&mut self, path: &str, running: bool) -> ArbiterOutcome {
        if !speaker_bluetooth::transport::is_a2dp_pcm_path(path) {
            return ArbiterOutcome::default();
        }
        let Some(address) = device_address_from_path(path) else {
            return ArbiterOutcome::default();
        };
        match self.pcms.get_mut(path) {
            Some(entry) => {
                if entry.running == running {
                    return ArbiterOutcome::default();
                }
                entry.running = running;
            }
            None => {
                self.pcms.insert(
                    Box::from(path),
                    PcmEntry {
                        address,
                        running,
                        delay_seq: 0,
                    },
                );
            }
        }
        self.apply_running_transition(address, running)
    }

    /// Records a `ClientDelay` update on `path` (used to break ties on restart).
    pub fn on_pcm_client_delay(&mut self, path: &str) {
        if let Some(entry) = self.pcms.get_mut(path) {
            self.seq = self.seq.saturating_add(1);
            entry.delay_seq = self.seq;
        }
    }

    /// Handles an `org.bluez.MediaTransport1.State` update (`"idle"`, `"pending"`,
    /// `"active"`).
    ///
    /// Per the PDF settle contract, `"active" -> "idle"` corroborates
    /// `AVDTP_SUSPEND` and settles an in-flight `Draining` or `ParkedRunning`
    /// handoff for `device` to `Idle` (cancelling the deadline timer).
    pub fn on_transport_state_changed(&mut self, device: BtAddress, state: &str) -> ArbiterOutcome {
        if !state.eq_ignore_ascii_case("idle") {
            return ArbiterOutcome::default();
        }
        if matches!(
            self.shared.handoff(),
            BtHandoffState::Draining | BtHandoffState::ParkedRunning
        ) && self.shared.handoff_device() == Some(device)
        {
            self.shared.settle_idle();
            if self.shared.get() == Some(device) {
                for entry in self.pcms.values_mut() {
                    if entry.address == device {
                        entry.running = false;
                    }
                }
                return self.promote_next_running();
            }
        }
        ArbiterOutcome::default()
    }

    /// Handles a PCM disappearing (`InterfacesRemoved`).
    pub fn on_pcm_removed(&mut self, path: &str) -> ArbiterOutcome {
        let Some(removed) = self.pcms.remove(path) else {
            return ArbiterOutcome::default();
        };
        if !self.has_running_pcm(removed.address) {
            self.paused_shutout.remove(&removed.address);
            if matches!(
                self.shared.handoff(),
                BtHandoffState::Draining | BtHandoffState::ParkedRunning
            ) && self.shared.handoff_device() == Some(removed.address)
            {
                self.shared.settle_idle();
            }
        }
        if !self.pcms.values().any(|e| e.address == removed.address) {
            self.player_playing.remove(&removed.address);
        }
        if self.shared.get() == Some(removed.address) && !self.has_running_pcm(removed.address) {
            return self.promote_next_running();
        }
        ArbiterOutcome::default()
    }

    fn has_running_pcm(&self, address: BtAddress) -> bool {
        self.pcms
            .values()
            .any(|e| e.running && e.address == address)
    }

    fn apply_running_transition(&mut self, address: BtAddress, running: bool) -> ArbiterOutcome {
        if running {
            // A device we are draining/parking whose PCM re-opens (a spurious
            // fresh edge while its AVRCP player is still paused) must not steal
            // the slot back: its `Running == true` is suppressed until a genuine
            // `MediaPlayer1.Status` paused->playing resume trigger.
            let handoff = self.shared.handoff();
            let handoff_device = self.shared.handoff_device();
            if matches!(
                handoff,
                BtHandoffState::Draining | BtHandoffState::ParkedRunning
            ) && handoff_device == Some(address)
            {
                tracing::debug!(
                    device = %address,
                    state = ?handoff,
                    "Handoff device PCM still/re-opened; suppressing until resume"
                );
                return ArbiterOutcome::default();
            }

            // PDF: a bare `PCM Running == true` edge is NOT a play intent when
            // the phone's `MediaPlayer1.Status` is `paused`/`stopped`. System
            // sounds, UI clicks, and web audio reopen A2DP for ~3 s without
            // touching `MediaPlayer1.Status`; re-acquiring here would steal the
            // slot from a paused MPD. A genuine `paused|stopped -> playing`
            // Status edge promotes instead (see `on_player_status_changed`).
            if self.player_playing.get(&address) == Some(&false) {
                tracing::debug!(
                    device = %address,
                    "PCM running but MediaPlayer1.Status paused/stopped; not acquiring"
                );
                return ArbiterOutcome::default();
            }

            match self.shared.get() {
                None => {
                    self.shared.set(Some(address));
                    self.paused_shutout.remove(&address);
                    self.shared.mark_active();
                    tracing::info!(device = %address, "Active Bluetooth source acquired");
                    ArbiterOutcome {
                        active_changed: Some(Some(address)),
                        pause_device: None,
                    }
                }
                Some(current) if current == address => ArbiterOutcome::default(),
                Some(current) if self.player_playing.get(&current) == Some(&false) => {
                    // The current active device's AVRCP player is already
                    // paused/stopped but its A2DP writer lingers `Running`.
                    // A genuinely new player must not be shut out behind it, so
                    // hand over and park the stale writer (never
                    // DisconnectProfile, which would drop the ACL).
                    self.shared.set(Some(address));
                    self.paused_shutout.remove(&address);
                    self.shared.mark_active();
                    tracing::info!(
                        previous = %current,
                        new_active = %address,
                        "Active Bluetooth source paused; handing over to newly playing device"
                    );
                    ArbiterOutcome {
                        active_changed: Some(Some(address)),
                        pause_device: None,
                    }
                }
                Some(current) => {
                    let pause_device = self.paused_shutout.insert(address).then_some(address);
                    if pause_device.is_some() {
                        tracing::info!(
                            active = %current,
                            shut_out = %address,
                            "Shut-out Bluetooth source detected; requesting AVRCP Pause"
                        );
                    }
                    ArbiterOutcome {
                        active_changed: None,
                        pause_device,
                    }
                }
            }
        } else {
            // The writer stopped: the device is no longer a shut-out active
            // stream, so clear its mark and allow a fresh re-pause next time.
            self.paused_shutout.remove(&address);
            if !self.has_running_pcm(address)
                && matches!(
                    self.shared.handoff(),
                    BtHandoffState::Draining | BtHandoffState::ParkedRunning
                )
                && self.shared.handoff_device() == Some(address)
            {
                self.shared.settle_idle();
            }
            if self.shared.get() == Some(address) && !self.has_running_pcm(address) {
                return self.promote_next_running();
            }
            ArbiterOutcome::default()
        }
    }

    fn promote_next_running(&mut self) -> ArbiterOutcome {
        let mut next: Vec<(&str, &PcmEntry)> = self
            .pcms
            .iter()
            .filter(|(_, e)| e.running && self.player_playing.get(&e.address) != Some(&false))
            .map(|(p, e)| (p.as_ref(), e))
            .collect();
        // Prefer the stream with the most recent ClientDelay if any, otherwise
        // deterministic lexicographic path order.
        next.sort_by(|(pa, ea), (pb, eb)| eb.delay_seq.cmp(&ea.delay_seq).then_with(|| pa.cmp(pb)));
        let new_active = next.first().map(|(_, e)| e.address);
        let prev = self.shared.get();
        self.shared.set(new_active);
        if let Some(addr) = new_active {
            self.paused_shutout.remove(&addr);
            self.shared.mark_active();
            tracing::info!(device = %addr, "Active Bluetooth source promoted");
        } else if prev.is_some() {
            self.shared.mark_idle();
            tracing::info!("Active Bluetooth source released (idle)");
        }
        ArbiterOutcome {
            active_changed: (new_active != prev).then_some(new_active),
            pause_device: None,
        }
    }

    /// PDF critical path: the active Bluetooth device must yield to another
    /// source (MPD started playing). Moves to `Draining` and starts a new
    /// handoff epoch on the shared owner. The caller sends AVRCP `Pause` and
    /// spawns the settle watcher.
    pub fn begin_handoff(&mut self, device: BtAddress) -> ArbiterOutcome {
        let _epoch = self.shared.begin_handoff(device);
        tracing::info!(device = %device, "Bluetooth handoff started; draining A2DP writer");
        ArbiterOutcome {
            active_changed: None,
            pause_device: Some(device),
        }
    }

    /// Current handoff generation (guards stale background timers).
    #[must_use]
    pub fn handoff_epoch(&self) -> u64 {
        self.shared.epoch()
    }

    /// PDF settle completion: the phone closed its own writer (`Running` false).
    pub fn settle_idle(&mut self) {
        self.shared.settle_idle();
    }

    /// PDF settle-deadline expiry: the writer is still `Running` after the
    /// deadline, so park it (never `DisconnectProfile`).
    pub fn park_lingering(&mut self) {
        self.shared.park_lingering();
    }
}

/// Shared active-device state mirrored on D-Bus, and the single owner of the
/// PDF handoff state machine (`handoff` + `handoff_device` + `handoff_epoch`).
///
/// Both the run loop (`ActiveSourceState`) and the D-Bus `PauseActive` handler
/// operate on the same handoff state through this handle, so there is exactly
/// one source of truth and one epoch counter.
#[derive(Debug, Clone, Default)]
pub struct SharedActiveSource {
    inner: Arc<Mutex<SharedInner>>,
}

#[derive(Debug, Default)]
struct SharedInner {
    active: Option<BtAddress>,
    handoff: BtHandoffState,
    handoff_device: Option<BtAddress>,
    epoch: u64,
    /// Handle of the in-flight settle deadline timer, aborted on settle/resume/new handoff.
    watcher: Option<tokio::task::JoinHandle<()>>,
    /// Handle of the in-flight AVRCP Pause retry timer, aborted on settle/resume/new handoff.
    retry_watcher: Option<tokio::task::JoinHandle<()>>,
}

impl SharedInner {
    fn abort_timers(&mut self) {
        if let Some(h) = self.watcher.take() {
            h.abort();
        }
        if let Some(h) = self.retry_watcher.take() {
            h.abort();
        }
    }
}

/// Timer slot owned by [`SharedActiveSource`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatcherSlot {
    /// Settle deadline timer (`Draining -> ParkedRunning`).
    Settle,
    /// Single AVRCP `Pause` retry timer (`T_retry`).
    Retry,
}

impl SharedActiveSource {
    /// Creates an empty shared active source.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SharedInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Reads the current active device.
    #[must_use]
    pub fn get(&self) -> Option<BtAddress> {
        self.lock().active
    }

    /// Updates the current active device.
    pub fn set(&self, device: Option<BtAddress>) {
        self.lock().active = device;
    }

    /// Returns the current handoff state.
    #[must_use]
    pub fn handoff(&self) -> BtHandoffState {
        self.lock().handoff
    }

    /// Returns the device whose handoff is in progress, if any.
    #[must_use]
    pub fn handoff_device(&self) -> Option<BtAddress> {
        self.lock().handoff_device
    }

    /// Returns the current handoff epoch (guards stale settle timers).
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    /// Begins a handoff for `device`: moves to `Draining`, records the device,
    /// bumps the epoch, and aborts any prior settle/retry timers. Returns the
    /// epoch the new timers must guard on.
    #[must_use]
    pub fn begin_handoff(&self, device: BtAddress) -> u64 {
        let mut g = self.lock();
        g.handoff = BtHandoffState::Draining;
        g.handoff_device = Some(device);
        g.epoch = g.epoch.saturating_add(1);
        g.abort_timers();
        g.epoch
    }

    /// Records a timer handle in `slot` for the current handoff, aborting any prior handle.
    pub fn set_timer(&self, slot: WatcherSlot, handle: tokio::task::JoinHandle<()>) {
        let mut g = self.lock();
        let target = match slot {
            WatcherSlot::Settle => &mut g.watcher,
            WatcherSlot::Retry => &mut g.retry_watcher,
        };
        if let Some(old) = target.replace(handle) {
            old.abort();
        }
    }

    /// Settles an in-flight `Draining` or `ParkedRunning` handoff to `Idle`
    /// (writer closed), advances the epoch, and aborts pending timers.
    pub fn settle_idle(&self) {
        let mut g = self.lock();
        if matches!(
            g.handoff,
            BtHandoffState::Draining | BtHandoffState::ParkedRunning
        ) {
            g.handoff = BtHandoffState::Idle;
            g.handoff_device = None;
            g.epoch = g.epoch.saturating_add(1);
            g.abort_timers();
            tracing::info!("Bluetooth handoff settled; A2DP writer closed, ACL preserved");
        }
    }

    /// Parks the lingering writer (`BT_PARKED_RUNNING`).
    pub fn park_lingering(&self) {
        let mut g = self.lock();
        if g.handoff == BtHandoffState::Draining {
            g.handoff = BtHandoffState::ParkedRunning;
            tracing::info!(
                device = ?g.handoff_device,
                "A2DP writer still running past settle deadline; parking (BT_PARKED_RUNNING)"
            );
        }
    }

    /// Applies a resume trigger for `device`: if it is the handoff device and
    /// the handoff is `Draining`/`ParkedRunning`, promote back to `Active`.
    /// Returns `true` when the handoff was cancelled (caller promotes the
    /// device and reports `active_changed` based on its own active state).
    #[must_use]
    pub fn on_resume(&self, device: BtAddress) -> bool {
        let mut g = self.lock();
        if matches!(
            g.handoff,
            BtHandoffState::Draining | BtHandoffState::ParkedRunning
        ) && g.handoff_device == Some(device)
        {
            g.handoff = BtHandoffState::Active;
            g.handoff_device = None;
            g.epoch = g.epoch.saturating_add(1);
            g.abort_timers();
            g.active = Some(device);
            return true;
        }
        false
    }

    /// Clears the handoff back to `Active` (a device acquired/promoted the slot).
    pub fn mark_active(&self) {
        let mut g = self.lock();
        g.handoff = BtHandoffState::Active;
        g.handoff_device = None;
        g.abort_timers();
    }

    /// Clears the handoff to `Idle` (no active device).
    pub fn mark_idle(&self) {
        let mut g = self.lock();
        g.handoff = BtHandoffState::Idle;
        g.handoff_device = None;
        g.abort_timers();
    }
}

/// D-Bus interface serving `org.speaker.Bluetooth1` (`ActiveDevice`, `PauseActive`).
#[derive(Debug)]
pub struct ActiveSourceIface {
    shared: SharedActiveSource,
    control_conn: Option<Connection>,
}

impl ActiveSourceIface {
    /// Creates an interface backed by `shared` (without remote `BlueZ` pause control).
    #[must_use]
    pub fn new(shared: SharedActiveSource) -> Self {
        Self {
            shared,
            control_conn: None,
        }
    }

    /// Creates an interface backed by `shared` and `control_conn` for `PauseActive`.
    #[must_use]
    pub fn with_connection(shared: SharedActiveSource, control_conn: Connection) -> Self {
        Self {
            shared,
            control_conn: Some(control_conn),
        }
    }
}

#[zbus::interface(name = "org.speaker.Bluetooth1")]
impl ActiveSourceIface {
    /// Canonical MAC address of the active audio source, or `""` when idle.
    #[zbus(property)]
    fn active_device(&self) -> String {
        format_active_device(self.shared.get())
    }

    /// Pauses the currently active Bluetooth player when another audio source
    /// takes over, and starts the PDF handoff state machine (`BT_ACTIVE` ->
    /// `BT_DRAINING`). The caller (audio-manager) has already switched the DSP
    /// route synchronously; this sends AVRCP `Pause` off the critical path.
    async fn pause_active(&self) {
        let Some(conn) = self.control_conn.as_ref() else {
            return;
        };
        let Some(device) = self.shared.get() else {
            return;
        };
        // PDF critical path: the DSP route was already switched to MPD by
        // audio-manager. Begin the handoff (single owner: SharedActiveSource),
        // send AVRCP Pause, then spawn the single retry timer and the pure
        // deadline timer (event-driven signals settle `Draining -> Idle`; the
        // deadline timer parks lingering writers in `ParkedRunning`). Never
        // calls `DisconnectProfile`.
        let epoch = self.shared.begin_handoff(device);
        pause_remote_player(conn, device).await;
        let retry_handle = spawn_pause_retry(
            conn.clone(),
            self.shared.clone(),
            device,
            epoch,
            PAUSE_RETRY_DELAY,
        );
        self.shared.set_timer(WatcherSlot::Retry, retry_handle);
        let settle_handle = spawn_settle_timer(self.shared.clone(), device, epoch, SETTLE_DEADLINE);
        self.shared.set_timer(WatcherSlot::Settle, settle_handle);
        tracing::info!(%device, "PauseActive: AVRCP Pause sent; BT handoff draining");
    }
}

/// Serves [`ActiveSourceIface`] on `connection` under `org.speaker.Bluetooth`.
///
/// # Errors
/// Returns `zbus::Error` if serving the object or requesting the bus name fails.
pub async fn serve_active_source_on(
    connection: &Connection,
    shared: SharedActiveSource,
) -> Result<SignalEmitter<'static>, zbus::Error> {
    connection
        .object_server()
        .at(
            ACTIVE_SOURCE_OBJECT_PATH,
            ActiveSourceIface::with_connection(shared, connection.clone()),
        )
        .await?;
    connection.request_name(ACTIVE_SOURCE_DBUS_NAME).await?;
    let emitter = SignalEmitter::new(connection, ACTIVE_SOURCE_OBJECT_PATH)?.to_owned();
    Ok(emitter)
}

async fn fetch_bluez_objects(conn: &Connection) -> Option<ManagedObjects> {
    let builder = match ObjectManagerProxy::builder(conn)
        .destination("org.bluez")
        .and_then(|b| b.path("/"))
    {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(error = %e, "Failed to configure BlueZ ObjectManager proxy");
            return None;
        }
    };
    let mgr = match builder.build().await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = %e, "Failed to build BlueZ ObjectManager proxy");
            return None;
        }
    };
    match mgr.get_managed_objects().await {
        Ok(objs) => Some(objs),
        Err(e) => {
            tracing::warn!(error = %e, "Failed to query BlueZ managed objects");
            None
        }
    }
}

/// Pause-target selection shared by the arbiter and the integration tests.
///
/// `select_pause_target` and `pause_remote_player` are declared `pub` inside
/// this private module and re-exported with conditional visibility below —
/// `pub(crate)` in production (never public API), `pub` under `test-util` —
/// so a single definition serves both builds.
mod pause_seam {
    use speaker_bluetooth::connection::{DbusClient, ManagedObjects};
    use speaker_bluetooth::{BtAddress, device_address_from_path};
    use zbus::{Connection, Proxy};

    use super::fetch_bluez_objects;

    /// Selects the `BlueZ` D-Bus object path and interface (`MediaPlayer1` preferred,
    /// falling back to `MediaControl1`) to pause `device`.
    #[must_use]
    pub fn select_pause_target(
        objects: &ManagedObjects,
        device: BtAddress,
    ) -> Option<(Box<str>, &'static str)> {
        if let Some(player_path) = DbusClient::find_player_path_for_device(objects, device) {
            return Some((player_path, "org.bluez.MediaPlayer1"));
        }
        find_media_control_path(objects, device).map(|p| (p, "org.bluez.MediaControl1"))
    }

    /// Sends `Pause` to `device`'s `BlueZ` player (best-effort).
    pub async fn pause_remote_player(conn: &Connection, device: BtAddress) {
        let Some(objects) = fetch_bluez_objects(conn).await else {
            return;
        };
        let Some((target_path, iface)) = select_pause_target(&objects, device) else {
            tracing::debug!(%device, "No BlueZ MediaPlayer1 or MediaControl1 found for device");
            return;
        };
        let builder = match zbus::proxy::Builder::<Proxy<'_>>::new(conn)
            .destination("org.bluez")
            .and_then(|b| b.path(target_path.as_ref()))
            .and_then(|b| b.interface(iface))
        {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(%device, path = %target_path, iface, error = %e, "Invalid BlueZ pause proxy params");
                return;
            }
        };
        let proxy = match builder.build().await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(%device, path = %target_path, iface, error = %e, "Failed to build BlueZ pause proxy");
                return;
            }
        };
        match proxy.call_method("Pause", &()).await {
            Ok(_) => tracing::info!(%device, path = %target_path, iface, "Paused Bluetooth player"),
            Err(e) => {
                tracing::warn!(%device, path = %target_path, iface, error = %e, "Failed to pause Bluetooth player");
            }
        }
    }

    /// Finds the `org.bluez.MediaControl1` object path for `device` (PDF fallback
    /// when no `org.bluez.MediaPlayer1` object is present).
    fn find_media_control_path(objects: &ManagedObjects, device: BtAddress) -> Option<Box<str>> {
        objects
            .iter()
            .find(|(path, ifaces)| {
                device_address_from_path(path.as_str()) == Some(device)
                    && ifaces
                        .iter()
                        .any(|(iface, _)| iface.as_str() == "org.bluez.MediaControl1")
            })
            .map(|(path, _)| Box::from(path.as_str()))
    }
}

// Production only calls `pause_remote_player` from the arbiter;
// `select_pause_target` has no caller outside the seam, so it stays
// module-private in production and is exported solely for the tests that
// drive it directly.
#[cfg(not(feature = "test-util"))]
pub(crate) use pause_seam::pause_remote_player;

#[cfg(feature = "test-util")]
pub use pause_seam::{pause_remote_player, select_pause_target};

async fn apply_outcome(outcome: ArbiterOutcome, ctx: &ArbiterCtx<'_>) {
    if let Some(new_active) = outcome.active_changed {
        ctx.bt.set_active_source(new_active);
        if ctx.active_tx.send(new_active).is_err() {
            tracing::warn!(device = ?new_active, "Volume sync active-device receiver dropped");
        }
        if let Some(cover_art) = ctx.cover_art {
            cover_art.wake();
        }
        if let Some(emitter) = ctx.emitter
            && let Ok(iface_ref) = ctx
                .control_conn
                .object_server()
                .interface::<_, ActiveSourceIface>(ACTIVE_SOURCE_OBJECT_PATH)
                .await
            && let Err(e) = iface_ref.get().await.active_device_changed(emitter).await
        {
            tracing::warn!(error = %e, "Failed to emit ActiveDevice D-Bus property change");
        }
    }
    if let Some(addr) = outcome.pause_device {
        pause_remote_player(ctx.control_conn, addr).await;
    }
}

async fn seed_from_bt(state: &mut ActiveSourceState, ctx: &ArbiterCtx<'_>) -> bool {
    let snapshot = match ctx.bt.link_snapshot_async().await {
        Ok(snapshot) => snapshot,
        Err(e) => {
            tracing::warn!(error = %e, "Active-source arbiter seed snapshot failed; will retry on reconnect");
            return false;
        }
    };
    let player_states = fetch_bluez_objects(ctx.control_conn)
        .await
        .map(|objects| DbusClient::player_playing_states(&objects))
        .unwrap_or_default();
    let outcome = state.seed_with_players(
        snapshot
            .pcms
            .iter()
            .map(|p| (p.pcm_path.as_ref(), p.running)),
        player_states,
    );
    apply_outcome(outcome, ctx).await;
    true
}

struct ArbiterRules {
    props: MatchRule<'static>,
    added: MatchRule<'static>,
    removed: MatchRule<'static>,
    player_props: MatchRule<'static>,
    transport_props: MatchRule<'static>,
}

fn build_rules() -> Option<ArbiterRules> {
    let props = MatchRule::builder()
        .sender("org.bluealsa")
        .and_then(|b| b.interface("org.freedesktop.DBus.Properties"))
        .and_then(|b| b.member("PropertiesChanged"))
        .map(zbus::match_rule::Builder::build)
        .ok()?;
    let added = MatchRule::builder()
        .sender("org.bluealsa")
        .and_then(|b| b.interface("org.freedesktop.DBus.ObjectManager"))
        .and_then(|b| b.member("InterfacesAdded"))
        .map(zbus::match_rule::Builder::build)
        .ok()?;
    let removed = MatchRule::builder()
        .sender("org.bluealsa")
        .and_then(|b| b.interface("org.freedesktop.DBus.ObjectManager"))
        .and_then(|b| b.member("InterfacesRemoved"))
        .map(zbus::match_rule::Builder::build)
        .ok()?;
    let player_props = MatchRule::builder()
        .sender("org.bluez")
        .and_then(|b| b.interface("org.freedesktop.DBus.Properties"))
        .and_then(|b| b.member("PropertiesChanged"))
        .and_then(|b| b.arg0ns("org.bluez.MediaPlayer1"))
        .map(zbus::match_rule::Builder::build)
        .ok()?;
    let transport_props = MatchRule::builder()
        .sender("org.bluez")
        .and_then(|b| b.interface("org.freedesktop.DBus.Properties"))
        .and_then(|b| b.member("PropertiesChanged"))
        .and_then(|b| b.arg0ns("org.bluez.MediaTransport1"))
        .map(zbus::match_rule::Builder::build)
        .ok()?;
    Some(ArbiterRules {
        props,
        added,
        removed,
        player_props,
        transport_props,
    })
}

type DbusIfaces = HashMap<String, HashMap<String, OwnedValue>>;

struct ArbiterCtx<'a> {
    bt: &'a BluetoothDevice,
    shared: &'a SharedActiveSource,
    emitter: Option<&'a SignalEmitter<'static>>,
    active_tx: &'a watch::Sender<Option<BtAddress>>,
    control_conn: &'a Connection,
    cover_art: Option<&'a crate::cover_provider::CoverArtShutdown>,
}

struct ArbiterStreams {
    props: MessageStream,
    added: MessageStream,
    removed: MessageStream,
    player_props: MessageStream,
    transport_props: MessageStream,
}

async fn handle_player_props_msg(
    msg: &zbus::Message,
    state: &mut ActiveSourceState,
    ctx: &ArbiterCtx<'_>,
    pending_resume: &mut Option<(BtAddress, tokio::time::Instant)>,
) {
    let Some(path) = msg.header().path().map(ToString::to_string) else {
        return;
    };
    let body = msg.body();
    if let Some(addr) = device_address_from_path(&path)
        && let Ok((iface, changed, _)) =
            body.deserialize::<(Box<str>, HashMap<String, Value<'_>>, Vec<String>)>()
        && iface.as_ref() == "org.bluez.MediaPlayer1"
        && let Some(status) = changed.get("Status").and_then(|v| <&str>::try_from(v).ok())
    {
        let playing = status.eq_ignore_ascii_case("playing");
        if let Some(outcome) = state.handle_player_status_event(
            addr,
            playing,
            tokio::time::Instant::now(),
            pending_resume,
        ) {
            apply_outcome(outcome, ctx).await;
        }
    }
}

#[cfg(feature = "test-util")]
/// Test seam for [`handle_player_props_msg`] with an emitter-less context.
pub async fn test_handle_player_props_msg(
    msg: &zbus::Message,
    state: &mut ActiveSourceState,
    bt: &BluetoothDevice,
    shared: &SharedActiveSource,
    active_tx: &watch::Sender<Option<BtAddress>>,
    control_conn: &Connection,
    pending_resume: &mut Option<(BtAddress, tokio::time::Instant)>,
) {
    let ctx = ArbiterCtx {
        bt,
        shared,
        emitter: None,
        active_tx,
        control_conn,
        cover_art: None,
    };
    handle_player_props_msg(msg, state, &ctx, pending_resume).await;
}

async fn drive_arbiter_streams(
    state: &mut ActiveSourceState,
    ctx: &ArbiterCtx<'_>,
    mut streams: ArbiterStreams,
) {
    // PDF `T_resume_debounce`: a `paused|stopped -> playing` edge for the
    // handoff device is held for `RESUME_DEBOUNCE` before promoting, so a
    // transient status flap cannot steal the slot back from MPD.
    let mut pending_resume: Option<(BtAddress, tokio::time::Instant)> = None;
    loop {
        tokio::select! {
            biased;
            () = async {
                match pending_resume {
                    Some((_, deadline)) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            }, if pending_resume.is_some() => {
                if let Some((addr, _)) = pending_resume.take() {
                    let still_handoff = ctx.shared.handoff_device() == Some(addr)
                        && matches!(
                            ctx.shared.handoff(),
                            BtHandoffState::Draining | BtHandoffState::ParkedRunning
                        );
                    let can_promote = still_handoff || ctx.shared.handoff() == BtHandoffState::Idle;
                    if can_promote && state.has_pcm(addr) {
                        let outcome = state.on_player_status_changed(addr, true);
                        apply_outcome(outcome, ctx).await;
                    } else {
                        tracing::debug!(%addr, "Resume debounce cancelled: device gone or handoff ended");
                    }
                }
            }
            msg = streams.added.next() => {
                let Some(Ok(msg)) = msg else { break; };
                if let Ok((path, ifaces)) = msg.body().deserialize::<(OwnedObjectPath, DbusIfaces)>()
                    && let Some(props) = ifaces.get("org.bluealsa.PCM1")
                {
                    let running = props
                        .get("Running")
                        .and_then(|v| bool::try_from(v).ok())
                        .unwrap_or(false);
                    let outcome = state.on_pcm_added(path.as_str(), running);
                    apply_outcome(outcome, ctx).await;
                }
            }
            msg = streams.removed.next() => {
                let Some(Ok(msg)) = msg else { break; };
                if let Ok((path, ifaces)) = msg.body().deserialize::<(OwnedObjectPath, Vec<String>)>()
                    && ifaces.iter().any(|i| i == "org.bluealsa.PCM1")
                {
                    let outcome = state.on_pcm_removed(path.as_str());
                    apply_outcome(outcome, ctx).await;
                }
            }
            msg = streams.props.next() => {
                let Some(Ok(msg)) = msg else { break; };
                let Some(path) = msg.header().path().map(ToString::to_string) else { continue; };
                if let Ok((iface, changed, _)) = msg.body().deserialize::<(Box<str>, HashMap<String, Value<'_>>, Vec<String>)>()
                    && iface.as_ref() == "org.bluealsa.PCM1"
                {
                    if changed.contains_key("ClientDelay") {
                        state.on_pcm_client_delay(&path);
                    }
                    if let Some(running) = changed.get("Running").and_then(|v| bool::try_from(v).ok()) {
                        let outcome = state.on_pcm_running_changed(&path, running);
                        apply_outcome(outcome, ctx).await;
                    }
                }
            }
            msg = streams.transport_props.next() => {
                let Some(Ok(msg)) = msg else { break; };
                let Some(path) = msg.header().path().map(ToString::to_string) else { continue; };
                if let Some(addr) = device_address_from_path(&path)
                    && let Ok((iface, changed, _)) = msg.body().deserialize::<(Box<str>, HashMap<String, Value<'_>>, Vec<String>)>()
                    && iface.as_ref() == "org.bluez.MediaTransport1"
                    && let Some(transport_state) = changed.get("State").and_then(|v| <&str>::try_from(v).ok())
                {
                    let outcome = state.on_transport_state_changed(addr, transport_state);
                    apply_outcome(outcome, ctx).await;
                }
            }
            msg = streams.player_props.next() => {
                let Some(Ok(msg)) = msg else { break; };
                handle_player_props_msg(&msg, state, ctx, &mut pending_resume).await;
            }
        }
    }
}

async fn publish_active_source(
    control_conn: &Connection,
    shared: &SharedActiveSource,
) -> Option<SignalEmitter<'static>> {
    match serve_active_source_on(control_conn, shared.clone()).await {
        Ok(emitter) => {
            tracing::info!(
                bus = ACTIVE_SOURCE_DBUS_NAME,
                path = ACTIVE_SOURCE_OBJECT_PATH,
                "Active Bluetooth source D-Bus service published"
            );
            Some(emitter)
        }
        Err(e) => {
            tracing::warn!(error = %e, "Failed to publish org.speaker.Bluetooth on D-Bus; continuing locally");
            None
        }
    }
}

/// Spawns the PDF single Pause retry for `device`'s handoff and returns its
/// join handle (aborted automatically if the handoff settles or resumes).
///
/// After [`PAUSE_RETRY_DELAY`], if the handoff epoch is unchanged, the handoff
/// is still `Draining` for `device`, and `MediaPlayer1.Status` still reports
/// `playing`, issues one more AVRCP `Pause`. A new handoff or a resume bumps the
/// epoch, so a stale retry can never fire against a fresh session.
fn spawn_pause_retry(
    conn: Connection,
    shared: SharedActiveSource,
    device: BtAddress,
    epoch: u64,
    delay: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        if shared.epoch() != epoch
            || shared.handoff() != BtHandoffState::Draining
            || shared.handoff_device() != Some(device)
        {
            return;
        }
        let Some(objects) = fetch_bluez_objects(&conn).await else {
            return;
        };
        let still_playing = DbusClient::player_playing_states(&objects)
            .into_iter()
            .find(|(addr, _)| *addr == device)
            .is_some_and(|(_, playing)| playing);
        if still_playing {
            pause_remote_player(&conn, device).await;
            tracing::info!(%device, "PauseActive: AVRCP Pause retry sent (still playing)");
        }
    })
}

/// Spawns the pure event-driven settle deadline timer for `device`'s handoff.
///
/// Teardown signals (`org.bluealsa.PCM1.Running -> false`, `InterfacesRemoved`,
/// and `org.bluez.MediaTransport1.State -> "idle"`) are handled immediately by
/// the D-Bus signal loop (`drive_arbiter_streams`) and abort this timer via
/// [`SharedActiveSource::settle_idle`]. If the deadline expires without natural
/// teardown and `epoch` is still current, transitions `Draining -> ParkedRunning`
/// (zero D-Bus polling, never calls `DisconnectProfile`).
fn spawn_settle_timer(
    shared: SharedActiveSource,
    device: BtAddress,
    epoch: u64,
    deadline: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(deadline).await;
        if shared.epoch() == epoch
            && shared.handoff() == BtHandoffState::Draining
            && shared.handoff_device() == Some(device)
        {
            shared.park_lingering();
        }
    })
}

/// Runs the active-source arbiter task forever.
pub async fn run_task(
    bt: BluetoothDevice,
    mut signal_conn: Connection,
    mut control_conn: Connection,
    active_tx: watch::Sender<Option<BtAddress>>,
    cover_art: Option<crate::cover_provider::CoverArtShutdown>,
) {
    let shared = SharedActiveSource::new();
    let mut emitter = publish_active_source(&control_conn, &shared).await;

    let Some(rules) = build_rules() else {
        tracing::error!("Failed to build active-source D-Bus match rules");
        return;
    };

    let mut state = ActiveSourceState::with_shared(shared.clone());
    let mut backoff = RECONNECT_BACKOFF_BASE;
    let mut need_reconnect = false;
    let mut seeded = false;

    loop {
        if need_reconnect {
            // Drop the previous SignalEmitter before requesting the bus name on
            // the replacement connection so the old connection cannot hold it.
            emitter = None;
            match tokio::try_join!(Connection::system(), Connection::system()) {
                Ok((sig, ctrl)) => {
                    signal_conn = sig;
                    control_conn = ctrl;
                    emitter = publish_active_source(&control_conn, &shared).await;
                    seeded = false;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Active-source arbiter D-Bus reconnect failed");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(RECONNECT_BACKOFF_MAX);
                    continue;
                }
            }
        }

        let streams = tokio::try_join!(
            MessageStream::for_match_rule(rules.props.clone(), &signal_conn, Some(PROPS_QUEUE)),
            MessageStream::for_match_rule(rules.added.clone(), &signal_conn, Some(IFACE_QUEUE)),
            MessageStream::for_match_rule(rules.removed.clone(), &signal_conn, Some(IFACE_QUEUE)),
            MessageStream::for_match_rule(
                rules.player_props.clone(),
                &signal_conn,
                Some(IFACE_QUEUE)
            ),
            MessageStream::for_match_rule(
                rules.transport_props.clone(),
                &signal_conn,
                Some(IFACE_QUEUE)
            ),
        );
        let Ok((props, added, removed, player_props, transport_props)) = streams else {
            need_reconnect = true;
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(RECONNECT_BACKOFF_MAX);
            continue;
        };
        // Subscribe BEFORE seeding so no `Running` / `InterfacesAdded` /
        // `InterfacesRemoved` signal can be missed between snapshot and stream
        // registration (subscribe-then-snapshot).
        let ctx = ArbiterCtx {
            bt: &bt,
            shared: &shared,
            emitter: emitter.as_ref(),
            active_tx: &active_tx,
            control_conn: &control_conn,
            cover_art: cover_art.as_ref(),
        };
        if !seeded {
            seeded = seed_from_bt(&mut state, &ctx).await;
            if !seeded {
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(RECONNECT_BACKOFF_MAX);
                continue;
            }
        }
        backoff = RECONNECT_BACKOFF_BASE;

        drive_arbiter_streams(
            &mut state,
            &ctx,
            ArbiterStreams {
                props,
                added,
                removed,
                player_props,
                transport_props,
            },
        )
        .await;

        need_reconnect = true;
        tracing::warn!("Active-source arbiter signal stream ended; reconnecting");
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(RECONNECT_BACKOFF_MAX);
    }
}
