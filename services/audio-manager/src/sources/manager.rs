//! Event-driven source manager orchestrating arbitration, DSP routing, persistence, and controls.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use speaker_dsp::DspDevice;
use speaker_mpd::{MpdDevice, MpdEvent, MpdPlaybackState, MpdSubsystem};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::Value;
use zbus::{Connection, MatchRule, MessageStream};

use crate::rate_watch::{
    DspRouteRequest, LoopbackState, RateWatchController, apply_route_request,
    reconcile_route_with_engine, spawn_subdevice_watcher,
};
use crate::sources::arbiter::{ArbiterOutcome, DspTarget, SourceArbiter, SourceStatusView};
use crate::sources::control::SourceControl;
use crate::sources::dbus_sources::{
    AudioSourcesSnapshot, SourceCommand, SourceCommandKind, emit_property_changes,
};
use crate::sources::registry::{
    AutoSwitchPolicy, CaptureSpec, ControlSpec, SourceId, SourceRegistry,
};
use crate::sources::state_file::{PersistedSourceState, SourceStateFile};
use crate::sources::uac2_watch::{SourceConnection, SourceWatchEvent, spawn_uac2_watcher};

/// Configuration for [`SourceManager`].
#[derive(Debug, Clone)]
pub struct SourceManagerConfig {
    /// Path to the `CamillaDSP` base YAML template (`/etc/camilladsp/crossover.yml`).
    pub camilladsp_config_path: PathBuf,
    /// Path to persisted source state (`/var/lib/speaker/source-state.json`).
    pub source_state_path: PathBuf,
    /// Fallback auto-switch policy when no state file exists yet.
    pub default_policy: AutoSwitchPolicy,
}

/// Coordinates [`SourceArbiter`], `CamillaDSP` input routing, pause adapters, and D-Bus publication.
pub struct SourceManager {
    arbiter: SourceArbiter,
    state_file: SourceStateFile,
    dsp: DspDevice,
    dsp_config_path: PathBuf,
    rate_ctrl: RateWatchController,
    control: Arc<dyn SourceControl>,
    snapshot: AudioSourcesSnapshot,
    dbus: Option<(Connection, SignalEmitter<'static>)>,
    desired_route: Option<DspRouteRequest>,
    last_sources_digest: Vec<(SourceId, &'static str, u32, bool)>,
    dsp_running: Option<bool>,
}

impl SourceManager {
    /// Builds a new [`SourceManager`], loading persisted state from `cfg.source_state_path`.
    #[must_use]
    pub fn new(
        registry: SourceRegistry,
        cfg: SourceManagerConfig,
        dsp: DspDevice,
        control: Arc<dyn SourceControl>,
        snapshot: AudioSourcesSnapshot,
        dbus: Option<(Connection, SignalEmitter<'static>)>,
    ) -> Self {
        let state_file = SourceStateFile::new(&cfg.source_state_path);
        let persisted = if cfg.source_state_path.exists() {
            state_file.load().unwrap_or_else(|e| {
                warn!(error = %e, "Failed to load source state file, using defaults");
                PersistedSourceState {
                    auto_switch_policy: cfg.default_policy,
                    ..PersistedSourceState::default()
                }
            })
        } else {
            PersistedSourceState {
                auto_switch_policy: cfg.default_policy,
                ..PersistedSourceState::default()
            }
        };
        let arbiter = SourceArbiter::new(registry, persisted);
        let initial_views = arbiter.status_views();
        let last_sources_digest = snapshot_digest(&initial_views);
        snapshot.update(
            arbiter.active().cloned(),
            arbiter.pinned().cloned(),
            arbiter.policy(),
            initial_views,
        );

        Self {
            arbiter,
            state_file,
            dsp,
            dsp_config_path: cfg.camilladsp_config_path,
            rate_ctrl: RateWatchController::new(),
            control,
            snapshot,
            dbus,
            desired_route: None,
            last_sources_digest,
            dsp_running: None,
        }
    }

    /// Returns a reference to the current arbiter state (useful for diagnostics/tests).
    #[must_use]
    pub const fn arbiter(&self) -> &SourceArbiter {
        &self.arbiter
    }

    /// Runs the production multi-source manager using the `hw:Loopback` ALSA ctl
    /// watcher and any configured `AlsaDirect` (UAC2) watchers.
    ///
    /// `system_conn` is the system-bus connection used to follow `bt-manager`'s
    /// Status-gated `ActiveDevice`; when `None` (e.g. host tests) the Bluetooth
    /// source is simply never activated.
    pub async fn run_with_alsa_loopback(
        mut self,
        cmd_tx: mpsc::Sender<SourceCommand>,
        cmd_rx: mpsc::Receiver<SourceCommand>,
        system_conn: Option<Connection>,
    ) {
        let mut watcher_handles = Vec::new();
        for def in self.arbiter.registry().definitions() {
            if let ControlSpec::MpdTcp { host, port } = &def.control {
                let mpd = MpdDevice::with_endpoint(host.clone(), *port);
                watcher_handles.push(tokio::spawn(run_mpd_play_watcher(
                    def.id.clone(),
                    mpd,
                    cmd_tx.clone(),
                )));
            }
        }
        if let Some(conn) = system_conn {
            watcher_handles.push(tokio::spawn(run_bt_active_device_watcher(
                conn,
                cmd_tx.clone(),
            )));
        }
        drop(cmd_tx);

        let (evt_tx, evt_rx) = mpsc::channel::<(SourceId, SourceWatchEvent, bool)>(64);
        let subdevices: Vec<u32> = self
            .arbiter
            .registry()
            .loopback_subdevices()
            .into_iter()
            .map(|(sub, _)| sub)
            .collect();
        let (loop_rx, ctl_handle) = spawn_subdevice_watcher(subdevices);
        let loop_fwd_handle =
            spawn_loopback_forwarder(self.arbiter.registry().clone(), loop_rx, evt_tx.clone());

        let mut uac2_handles = Vec::new();
        for (capture_dev, source_id) in self.arbiter.registry().alsa_direct_sources() {
            uac2_handles.push(spawn_uac2_watcher(source_id, capture_dev, evt_tx.clone()));
        }
        drop(evt_tx);

        self.run_with_events(cmd_rx, evt_rx).await;

        for handle in watcher_handles {
            abort_and_rethrow(handle).await;
        }
        abort_and_rethrow(loop_fwd_handle).await;
        join_and_rethrow(ctl_handle).await;
        for handle in uac2_handles {
            join_and_rethrow(handle).await;
        }
    }

    /// Runs the source-manager event loop from injected command and loopback event receivers.
    pub async fn run(
        &mut self,
        cmd_rx: mpsc::Receiver<SourceCommand>,
        loopback_rx: mpsc::Receiver<(u32, LoopbackState, bool)>,
    ) {
        let expected_loopbacks = self.arbiter.registry().loopback_subdevices().len();
        let (evt_tx, evt_rx) = mpsc::channel(64);
        let fwd = spawn_loopback_forwarder(self.arbiter.registry().clone(), loopback_rx, evt_tx);
        self.run_with_events_expected(cmd_rx, evt_rx, expected_loopbacks)
            .await;
        abort_and_rethrow(fwd).await;
    }

    /// Runs the source-manager event loop from injected command and unified source-watch receivers.
    pub async fn run_with_events(
        &mut self,
        cmd_rx: mpsc::Receiver<SourceCommand>,
        event_rx: mpsc::Receiver<(SourceId, SourceWatchEvent, bool)>,
    ) {
        let expected_watchers = self.arbiter.registry().loopback_subdevices().len()
            + self.arbiter.registry().alsa_direct_sources().len();
        self.run_with_events_expected(cmd_rx, event_rx, expected_watchers)
            .await;
    }

    async fn run_with_events_expected(
        &mut self,
        mut cmd_rx: mpsc::Receiver<SourceCommand>,
        mut event_rx: mpsc::Receiver<(SourceId, SourceWatchEvent, bool)>,
        expected_watchers: usize,
    ) {
        let mut seeded = expected_watchers == 0;
        let mut pending_seed: Vec<(SourceId, SourceWatchEvent)> = Vec::new();
        let mut seed_any_from_event = false;
        let seed_deadline = tokio::time::Instant::now() + Duration::from_secs(2);

        if let Some((conn, emitter)) = self.dbus.as_ref() {
            emit_property_changes(conn, emitter, true, true, true, true).await;
        }

        loop {
            let needs_retry = self.desired_route.as_ref().is_some_and(|req| {
                (req.streaming && !self.rate_ctrl.matches(&req.capture_device, req.rate_hz))
                    || (!req.streaming && req.force_apply)
            });
            let reconcile_interval = if needs_retry {
                Duration::from_millis(500)
            } else {
                Duration::from_secs(2)
            };
            let active_stream = self
                .desired_route
                .as_ref()
                .is_some_and(|r| r.streaming || r.force_apply);

            tokio::select! {
                maybe_cmd = cmd_rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        debug!("Source manager command channel closed; exiting");
                        break;
                    };
                    if matches!(cmd.kind, SourceCommandKind::Shutdown) {
                        if let Some(reply) = cmd.reply {
                            let _ = reply.send(Ok(()));
                        }
                        debug!("Source manager shutdown command received; exiting");
                        break;
                    }
                    let res = self.handle_command(cmd.kind).await;
                    if let Some(reply) = cmd.reply {
                        let _ = reply.send(res);
                    }
                }
                maybe_evt = event_rx.recv() => {
                    let Some((source_id, evt, from_event)) = maybe_evt else {
                        debug!("Source watcher channel closed; exiting");
                        break;
                    };
                    if !seeded {
                        seed_any_from_event |= from_event;
                        pending_seed.retain(|(id, _)| id != &source_id);
                        pending_seed.push((source_id, evt));
                        if pending_seed.len() >= expected_watchers {
                            let outcome = self.arbiter.seed_events(pending_seed.drain(..));
                            seeded = true;
                            self.apply_outcome(outcome, seed_any_from_event).await;
                        }
                    } else {
                        let outcome = self.arbiter.on_watch_event(&source_id, evt);
                        self.apply_outcome(outcome, from_event).await;
                    }
                }
                () = tokio::time::sleep_until(seed_deadline), if !seeded => {
                    warn!(
                        observed = pending_seed.len(),
                        expected = expected_watchers,
                        "Seed deadline elapsed before all source watchers reported; seeding with observed state"
                    );
                    let outcome = self.arbiter.seed_events(pending_seed.drain(..));
                    seeded = true;
                    self.apply_outcome(outcome, seed_any_from_event).await;
                }
                () = tokio::time::sleep(reconcile_interval), if active_stream => {
                    if let Some(req) = self.desired_route.clone() {
                        if req.streaming {
                            reconcile_route_with_engine(
                                &mut self.rate_ctrl,
                                &self.dsp,
                                &self.dsp_config_path,
                                &req,
                            )
                            .await;
                        } else if req.force_apply
                            && apply_route_request(
                                &mut self.rate_ctrl,
                                &self.dsp,
                                &self.dsp_config_path,
                                &req,
                                false,
                            )
                            .await
                            && let Some(desired) = self.desired_route.as_mut()
                        {
                            desired.force_apply = false;
                        }
                    }
                }
            }
        }
    }

    /// Processes a single D-Bus / internal [`SourceCommandKind`].
    ///
    /// # Errors
    /// Returns an error string when `id` is unknown.
    pub async fn handle_command(&mut self, kind: SourceCommandKind) -> Result<(), String> {
        debug!(?kind, "Handling audio source command");
        let outcome = match kind {
            SourceCommandKind::SelectSource(id) => self.arbiter.select_source(&id)?,
            SourceCommandKind::PinSource(id) => self.arbiter.pin_source(id.as_ref())?,
            SourceCommandKind::SetAutoSwitchPolicy(policy) => self.arbiter.set_policy(policy),
            SourceCommandKind::ReleaseSource(id) => self.arbiter.release_source(&id)?,
            SourceCommandKind::ReportPlayIntent(id) => self.arbiter.on_play_intent(&id),
            SourceCommandKind::BluetoothActiveDevice(active) => {
                self.arbiter.on_bluetooth_active(active)
            }
            SourceCommandKind::DspRunning(running) => {
                self.dsp_running = Some(running);
                self.publish_snapshot(false, false, false).await;
                return Ok(());
            }
            SourceCommandKind::Shutdown => return Ok(()),
        };
        self.apply_outcome(outcome, false).await;
        Ok(())
    }

    async fn apply_outcome(&mut self, outcome: ArbiterOutcome, from_event: bool) {
        if let Some(target) = outcome.dsp_target {
            let mut req = route_request_from_target(target);
            let applied = apply_route_request(
                &mut self.rate_ctrl,
                &self.dsp,
                &self.dsp_config_path,
                &req,
                from_event,
            )
            .await;
            if applied && !req.streaming {
                req.force_apply = false;
            }
            self.desired_route = Some(req);
        }

        for id in outcome.pause_sources {
            let ctrl = Arc::clone(&self.control);
            tokio::spawn(async move {
                if let Err(e) = ctrl.pause(&id).await {
                    warn!(source = %id, error = %e, "Failed to pause displaced audio source");
                } else {
                    info!(source = %id, "Paused displaced audio source");
                }
            });
        }

        if outcome.persist {
            let persisted = self.arbiter.persisted_state();
            if let Err(e) = self.state_file.save(&persisted).await {
                warn!(error = %e, "Failed to persist source state");
            }
        }

        self.publish_snapshot(
            outcome.active_changed.is_some(),
            outcome.pinned_changed.is_some(),
            outcome.policy_changed.is_some(),
        )
        .await;
    }

    fn effective_status_views(&self) -> Vec<SourceStatusView> {
        let mut views = self.arbiter.status_views();
        if self.dsp_running == Some(false) {
            for view in &mut views {
                if view.is_active
                    && view.state == "streaming"
                    && self
                        .arbiter
                        .registry()
                        .get(&view.id)
                        .is_some_and(|def| matches!(def.capture, CaptureSpec::AlsaDirect { .. }))
                {
                    view.state = "connected";
                }
            }
        }
        views
    }

    async fn publish_snapshot(
        &mut self,
        active_changed: bool,
        pinned_changed: bool,
        policy_changed: bool,
    ) {
        let views = self.effective_status_views();
        let new_digest = snapshot_digest(&views);
        let sources_changed = new_digest != self.last_sources_digest;
        if sources_changed || active_changed || pinned_changed || policy_changed {
            self.last_sources_digest = new_digest;
            self.snapshot.update(
                self.arbiter.active().cloned(),
                self.arbiter.pinned().cloned(),
                self.arbiter.policy(),
                views,
            );
            if let Some((conn, emitter)) = self.dbus.as_ref() {
                emit_property_changes(
                    conn,
                    emitter,
                    active_changed,
                    pinned_changed,
                    policy_changed,
                    sources_changed,
                )
                .await;
            }
        }
    }
}

fn route_request_from_target(target: DspTarget) -> DspRouteRequest {
    DspRouteRequest {
        capture_device: target.capture_device,
        rate_hz: target.rate_hz,
        streaming: target.streaming,
        force_apply: target.force_detach,
    }
}

fn snapshot_digest(views: &[SourceStatusView]) -> Vec<(SourceId, &'static str, u32, bool)> {
    views
        .iter()
        .map(|v| (v.id.clone(), v.state, v.sample_rate_hz, v.is_active))
        .collect()
}

/// Watches an MPD source via `idle` (`MpdSubsystem::Player`) and emits
/// [`SourceCommandKind::ReportPlayIntent`] on `Stopped/Paused -> Playing` transitions
/// so unpausing `rmpd` triggers handover even when ALSA stays open across pause.
pub async fn run_mpd_play_watcher(
    source_id: SourceId,
    mpd: MpdDevice,
    cmd_tx: mpsc::Sender<SourceCommand>,
) {
    let mut backoff = Duration::from_millis(500);
    let max_backoff = Duration::from_secs(5);
    let mut was_playing = false;

    loop {
        if cmd_tx.is_closed() {
            return;
        }
        match mpd.subscribe_events().await {
            Ok(mut events) => {
                backoff = Duration::from_millis(500);
                let mut status_backoff = Duration::from_millis(500);
                let mut needs_status_sync = true;

                loop {
                    if needs_status_sync && let Ok(status) = mpd.read_status().await {
                        needs_status_sync = false;
                        status_backoff = Duration::from_millis(500);
                        let playing = status.state == MpdPlaybackState::Playing;
                        if playing && !was_playing {
                            info!(source = %source_id, "MPD player resumed; reporting play intent");
                            if cmd_tx
                                .send(SourceCommand::fire_and_forget(
                                    SourceCommandKind::ReportPlayIntent(source_id.clone()),
                                ))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        was_playing = playing;
                    }

                    tokio::select! {
                        () = cmd_tx.closed() => return,
                        () = tokio::time::sleep(status_backoff), if needs_status_sync => {
                            status_backoff = (status_backoff * 2).min(max_backoff);
                        }
                        maybe_evt = events.recv() => {
                            let Some(evt) = maybe_evt else {
                                break;
                            };
                            match evt {
                                MpdEvent::SubsystemChanged(MpdSubsystem::Player) => {
                                    needs_status_sync = true;
                                    status_backoff = Duration::from_millis(500);
                                }
                                MpdEvent::Disconnected(_) => break,
                                MpdEvent::SubsystemChanged(_) => {}
                            }
                        }
                    }
                }
            }
            Err(e) => {
                debug!(source = %source_id, error = %e, "MPD play watcher connect failed; retrying");
            }
        }

        tokio::select! {
            () = cmd_tx.closed() => return,
            () = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(max_backoff);
    }
}

/// Typed proxy for `bt-manager`'s `org.speaker.Bluetooth1` `ActiveDevice`.
#[zbus::proxy(
    interface = "org.speaker.Bluetooth1",
    default_service = "org.speaker.Bluetooth",
    default_path = "/org/speaker/bluetooth"
)]
trait BluetoothIface {
    /// The currently active Bluetooth device (empty when none).
    #[zbus(property)]
    fn active_device(&self) -> zbus::Result<String>;
}

/// Follows `bt-manager`'s Status-gated `ActiveDevice` and emits
/// [`SourceCommandKind::BluetoothActiveDevice`] so the Bluetooth source is
/// activated only on a genuine play/pause change, never on a raw PCM edge.
///
/// Uses a raw `PropertiesChanged` [`MessageStream`] (subscribe-then-snapshot)
/// so same-value `"AA:BB:..." -> "AA:BB:..."` resume signals are never dropped
/// and `CacheProperties::No` never causes premature stream termination.
/// Reconnects with backoff if the system bus or `bt-manager` restarts.
pub async fn run_bt_active_device_watcher(conn: Connection, cmd_tx: mpsc::Sender<SourceCommand>) {
    let Ok(rule) = MatchRule::builder()
        .sender("org.speaker.Bluetooth")
        .and_then(|b| b.path("/org/speaker/bluetooth"))
        .and_then(|b| b.interface("org.freedesktop.DBus.Properties"))
        .and_then(|b| b.member("PropertiesChanged"))
        .and_then(|b| b.arg(0, "org.speaker.Bluetooth1"))
        .map(zbus::match_rule::Builder::build)
    else {
        warn!("Failed to build org.speaker.Bluetooth1 PropertiesChanged match rule");
        return;
    };

    let mut backoff = Duration::from_millis(500);
    let max_backoff = Duration::from_secs(5);
    let mut last_emitted: Option<bool> = None;

    loop {
        if cmd_tx.is_closed() {
            return;
        }
        // Subscribe BEFORE reading the initial property so no `ActiveDevice`
        // change can be missed between snapshot and signal registration.
        let mut changes = match MessageStream::for_match_rule(rule.clone(), &conn, Some(64)).await {
            Ok(s) => s,
            Err(e) => {
                debug!(error = %e, "bt-manager ActiveDevice signal subscribe failed; retrying");
                backoff_sleep(&cmd_tx, backoff).await;
                backoff = (backoff * 2).min(max_backoff);
                continue;
            }
        };

        let proxy = match BluetoothIfaceProxy::builder(&conn)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
        {
            Ok(p) => p,
            Err(e) => {
                debug!(error = %e, "bt-manager ActiveDevice proxy build failed; retrying");
                backoff_sleep(&cmd_tx, backoff).await;
                backoff = (backoff * 2).min(max_backoff);
                continue;
            }
        };
        backoff = Duration::from_millis(500);

        // Initial read on startup (or if state changed across a reconnect).
        // Ignore transient D-Bus errors (e.g. bt-manager still starting) rather
        // than masking them as `false` and releasing an active BT slot.
        match read_bt_active(&proxy).await {
            Ok(initial) if initial || last_emitted != Some(initial) => {
                last_emitted = Some(initial);
                if send_bt_active(&cmd_tx, initial).await.is_err() {
                    return;
                }
            }
            Ok(_) => {}
            Err(e) => {
                debug!(error = %e, "bt-manager ActiveDevice initial read failed; awaiting signal");
            }
        }

        loop {
            let msg = tokio::select! {
                () = cmd_tx.closed() => return,
                maybe_msg = changes.next() => {
                    let Some(Ok(msg)) = maybe_msg else {
                        break;
                    };
                    msg
                }
            };
            let body = msg.body();
            let Ok((iface, changed, _invalidated)) =
                body.deserialize::<(Box<str>, HashMap<String, Value<'_>>, Vec<String>)>()
            else {
                continue;
            };
            if iface.as_ref() != "org.speaker.Bluetooth1" {
                continue;
            }
            let Some(active) = changed
                .get("ActiveDevice")
                .and_then(|v| <&str>::try_from(v).ok())
                .map(|s| !s.is_empty())
            else {
                continue;
            };
            // Always forward non-empty `ActiveDevice` signals even when
            // `last_emitted` was already `Some(true)`: during a `BT_DRAINING` /
            // `BT_PARKED_RUNNING` handoff, `bt-manager` keeps `ActiveDevice`
            // non-empty and re-emits `PropertiesChanged` on a genuine resume so
            // audio-manager can reclaim the DSP route and pause MPD. Only
            // deduplicate repeated empty (`false -> false`) signals.
            if active || last_emitted != Some(false) {
                last_emitted = Some(active);
                info!(active, "bt-manager ActiveDevice changed");
                if send_bt_active(&cmd_tx, active).await.is_err() {
                    return;
                }
            }
        }
        // Stream ended (connection restart): reconnect after backoff.
        backoff_sleep(&cmd_tx, backoff).await;
        backoff = (backoff * 2).min(max_backoff);
    }
}

/// Reads whether `bt-manager` currently reports a non-empty `ActiveDevice`.
async fn read_bt_active(proxy: &BluetoothIfaceProxy<'_>) -> zbus::Result<bool> {
    proxy.active_device().await.map(|s| !s.is_empty())
}

/// Sends a [`SourceCommandKind::BluetoothActiveDevice`] update.
async fn send_bt_active(
    cmd_tx: &mpsc::Sender<SourceCommand>,
    active: bool,
) -> Result<(), mpsc::error::SendError<SourceCommand>> {
    cmd_tx
        .send(SourceCommand::fire_and_forget(
            SourceCommandKind::BluetoothActiveDevice(active),
        ))
        .await
}

/// Sleeps for `dur`, returning early if the command channel closes.
async fn backoff_sleep(cmd_tx: &mpsc::Sender<SourceCommand>, dur: Duration) {
    tokio::select! {
        () = cmd_tx.closed() => {}
        () = tokio::time::sleep(dur) => {}
    }
}

fn spawn_loopback_forwarder(
    registry: SourceRegistry,
    mut rx: mpsc::Receiver<(u32, LoopbackState, bool)>,
    tx: mpsc::Sender<(SourceId, SourceWatchEvent, bool)>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some((subdevice, state, from_event)) = rx.recv().await {
            let Some(source_id) = registry.by_loopback_subdevice(subdevice).cloned() else {
                continue;
            };
            let evt = SourceWatchEvent {
                connection: SourceConnection::AlwaysAvailable,
                streaming: state.active,
                rate_hz: state.rate_hz,
                capture_device: None,
            };
            if tx.send((source_id, evt, from_event)).await.is_err() {
                break;
            }
        }
    })
}

async fn abort_and_rethrow(handle: tokio::task::JoinHandle<()>) {
    handle.abort();
    join_and_rethrow(handle).await;
}

async fn join_and_rethrow(handle: tokio::task::JoinHandle<()>) {
    if let Err(join_err) = handle.await
        && join_err.is_panic()
    {
        std::panic::resume_unwind(join_err.into_panic());
    }
}
