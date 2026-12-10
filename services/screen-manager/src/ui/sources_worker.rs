//! Background workers for `org.speaker.AudioSources1` D-Bus routing and MPD (`rmpd`) monitoring.
//!
//! All D-Bus and MPD TCP I/O runs on dedicated worker threads (never on the Slint
//! render thread, per `M-NO-DBUS-ON-RENDER-THREAD`), publishing deltas into
//! [`crate::daemon::BtSharedUpdate`].

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use speaker_mpd::{
    ArtSource, DEFAULT_STATION_CACHE_CAPACITY, DEFAULT_STATION_CACHE_DIR,
    DEFAULT_STATIONS_MANIFEST_PATH, MpdArtKey, MpdDevice, MpdPlaybackState, MpdStatus,
    StationCache, StationManifest, StationNameSource, StreamArtResolver,
};
use zbus::{Connection, Proxy};

use crate::daemon::{BtSharedUpdate, COVER_DECODE_RETRY, decode_cover_bytes};
use crate::ui::now_playing::{
    AudioSourceEntry, AudioSourcesState, MpdCommand, MpdCommandQueue, SOURCE_ID_BLUETOOTH,
    SOURCE_ID_MPD, SourceCommand, SourceCommandQueue,
};

const AUDIO_MANAGER_DEST: &str = "org.speaker.AudioManager";
const AUDIO_SOURCES_PATH: &str = "/org/speaker/sources";
const AUDIO_SOURCES_IFACE: &str = "org.speaker.AudioSources1";

const COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Single source of truth with `StationCache::at`: the in-memory fallback
/// holds the same number of entries as the on-disk cache.
const CACHE_CAPACITY: std::num::NonZeroUsize =
    std::num::NonZeroUsize::new(DEFAULT_STATION_CACHE_CAPACITY).unwrap();
const PLAYING_POSITION_TICK: Duration = Duration::from_secs(1);
const DBUS_CALL_TIMEOUT: Duration = Duration::from_secs(2);

type RawSourceTuple = (String, String, String, u8, u32, bool);

fn default_mock_sources() -> AudioSourcesState {
    AudioSourcesState {
        active_source: Some(Box::from(SOURCE_ID_BLUETOOTH)),
        pinned_source: None,
        sources: vec![
            AudioSourceEntry {
                id: Box::from(SOURCE_ID_BLUETOOTH),
                display_name: Box::from("Bluetooth"),
                state: Box::from("idle"),
                sample_rate_hz: 0,
                is_active: true,
            },
            AudioSourceEntry {
                id: Box::from(SOURCE_ID_MPD),
                display_name: Box::from("Music Player"),
                state: Box::from("idle"),
                sample_rate_hz: 0,
                is_active: false,
            },
        ],
    }
}

fn publish_audio_sources(shared: &Arc<Mutex<BtSharedUpdate>>, state: AudioSourcesState) {
    let mut g = shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    g.audio_sources = Some(state);
}

fn publish_mpd_status(shared: &Arc<Mutex<BtSharedUpdate>>, status: MpdStatus) {
    let mut g = shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    g.mpd_playback = Some(status);
}

fn publish_mpd_cover(
    shared: &Arc<Mutex<BtSharedUpdate>>,
    cover: Option<crate::daemon::CoverPixelBuffer>,
    seed: Option<u32>,
) {
    let mut g = shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    g.mpd_cover = Some(cover);
    g.mpd_cover_seed = Some(seed);
}

fn publish_mpd_probed_codec(shared: &Arc<Mutex<BtSharedUpdate>>, codec: Option<&'static str>) {
    let mut g = shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    g.mpd_probed_codec = Some(codec);
}

fn publish_playlist(shared: &Arc<Mutex<BtSharedUpdate>>, update: crate::ui::PlaylistSharedUpdate) {
    let mut g = shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let pending = g
        .playlist
        .get_or_insert_with(crate::ui::PlaylistSharedUpdate::default);
    crate::ui::merge_playlist_update(pending, update);
}

fn sleep_interruptible(duration: Duration, running: &AtomicBool) {
    let mut remaining = duration;
    while !remaining.is_zero() && running.load(Ordering::Relaxed) {
        let slice = remaining.min(Duration::from_millis(100));
        std::thread::sleep(slice);
        remaining = remaining.saturating_sub(slice);
    }
}

async fn sleep_async_interruptible(duration: Duration, running: &AtomicBool) {
    let mut remaining = duration;
    while !remaining.is_zero() && running.load(Ordering::Relaxed) {
        let slice = remaining.min(Duration::from_millis(200));
        tokio::time::sleep(slice).await;
        remaining = remaining.saturating_sub(slice);
    }
}

/// Spawns the `audio-sources` D-Bus worker thread.
///
/// # Errors
/// Returns an [`std::io::Error`] if spawning the OS thread fails.
pub fn spawn_audio_sources_worker(
    shared: &Arc<Mutex<BtSharedUpdate>>,
    running: &Arc<AtomicBool>,
    commands: &SourceCommandQueue,
    mocked: bool,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let shared = Arc::clone(shared);
    let running = Arc::clone(running);
    let commands = commands.clone();
    std::thread::Builder::new()
        .name("audio-sources".into())
        .spawn(move || {
            if mocked {
                run_mock_audio_sources(&shared, &running, &commands);
                return;
            }
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                tracing::error!("Failed to build tokio runtime for audio-sources worker");
                return;
            };
            rt.block_on(run_live_audio_sources(&shared, &running, &commands));
        })
}

fn run_mock_audio_sources(
    shared: &Arc<Mutex<BtSharedUpdate>>,
    running: &AtomicBool,
    commands: &SourceCommandQueue,
) {
    let mut state = default_mock_sources();
    publish_audio_sources(shared, state.clone());
    while running.load(Ordering::Relaxed) {
        let mut changed = false;
        for cmd in commands.drain() {
            match cmd {
                SourceCommand::SelectSource(id) => {
                    if state.sources.iter().any(|s| s.id == id) {
                        state.active_source = Some(id.clone());
                        for s in &mut state.sources {
                            s.is_active = s.id == id;
                        }
                        changed = true;
                    }
                }
                SourceCommand::PinSource(pin) => {
                    state.pinned_source = pin;
                    changed = true;
                }
            }
        }
        if changed {
            publish_audio_sources(shared, state.clone());
        }
        std::thread::sleep(COMMAND_POLL_INTERVAL);
    }
}

async fn read_sources_snapshot(proxy: &Proxy<'_>) -> zbus::Result<AudioSourcesState> {
    let active_raw: String = proxy.get_property("ActiveSource").await?;
    let pinned_raw: String = proxy.get_property("PinnedSource").await?;
    let tuples: Vec<RawSourceTuple> = proxy.get_property("Sources").await?;

    let active_source = (!active_raw.is_empty()).then(|| Box::from(active_raw.as_str()));
    let pinned_source = (!pinned_raw.is_empty()).then(|| Box::from(pinned_raw.as_str()));
    let sources = tuples
        .into_iter()
        .map(
            |(id, display_name, state, _priority, sample_rate_hz, is_active)| AudioSourceEntry {
                id: id.into_boxed_str(),
                display_name: display_name.into_boxed_str(),
                state: state.into_boxed_str(),
                sample_rate_hz,
                is_active,
            },
        )
        .collect();

    Ok(AudioSourcesState {
        active_source,
        pinned_source,
        sources,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "D-Bus reconnect and select! event loop"
)]
async fn run_live_audio_sources(
    shared: &Arc<Mutex<BtSharedUpdate>>,
    running: &AtomicBool,
    commands: &SourceCommandQueue,
) {
    let mut backoff = Duration::from_secs(1);
    while running.load(Ordering::Relaxed) {
        let conn = match tokio::time::timeout(DBUS_CALL_TIMEOUT, Connection::system()).await {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                tracing::warn!(
                    error = %e,
                    backoff_ms = backoff.as_millis() as u64,
                    "System D-Bus unavailable; retrying audio-sources connection"
                );
                sleep_interruptible(backoff, running);
                backoff = (backoff * 2).min(Duration::from_secs(60));
                continue;
            }
            Err(_) => {
                tracing::warn!("System D-Bus connect timed out; retrying audio-sources connection");
                sleep_interruptible(backoff, running);
                backoff = (backoff * 2).min(Duration::from_secs(60));
                continue;
            }
        };

        let proxy_builder = match zbus::proxy::Builder::<zbus::Proxy<'_>>::new(&conn)
            .destination(AUDIO_MANAGER_DEST)
            .and_then(|b| b.path(AUDIO_SOURCES_PATH))
            .and_then(|b| b.interface(AUDIO_SOURCES_IFACE))
        {
            Ok(b) => b.cache_properties(zbus::proxy::CacheProperties::No),
            Err(e) => {
                tracing::warn!(error = %e, "Invalid AudioSources1 proxy target");
                sleep_interruptible(backoff, running);
                backoff = (backoff * 2).min(Duration::from_secs(60));
                continue;
            }
        };

        let proxy = match tokio::time::timeout(DBUS_CALL_TIMEOUT, proxy_builder.build()).await {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "Failed to build AudioSources1 proxy");
                sleep_interruptible(backoff, running);
                backoff = (backoff * 2).min(Duration::from_secs(60));
                continue;
            }
            Err(_) => {
                tracing::warn!("Timed out building AudioSources1 proxy");
                sleep_interruptible(backoff, running);
                backoff = (backoff * 2).min(Duration::from_secs(60));
                continue;
            }
        };

        let mut snapshot_dirty = false;
        let mut has_initial_snapshot = match tokio::time::timeout(
            DBUS_CALL_TIMEOUT,
            read_sources_snapshot(&proxy),
        )
        .await
        {
            Ok(Ok(initial)) => {
                publish_audio_sources(shared, initial);
                backoff = Duration::from_secs(1);
                true
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "Initial AudioSources1 snapshot failed; rebuilding proxy");
                sleep_interruptible(backoff, running);
                backoff = (backoff * 2).min(Duration::from_secs(10));
                continue;
            }
            Err(_) => {
                tracing::warn!("Initial AudioSources1 snapshot timed out; rebuilding proxy");
                sleep_interruptible(backoff, running);
                backoff = (backoff * 2).min(Duration::from_secs(10));
                continue;
            }
        };

        let props_proxy = match zbus::fdo::PropertiesProxy::builder(&conn)
            .destination(AUDIO_MANAGER_DEST)
            .and_then(|b| b.path(AUDIO_SOURCES_PATH))
        {
            Ok(b) => match b.build().await {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, "Failed to build PropertiesProxy for AudioSources1");
                    None
                }
            },
            Err(e) => {
                tracing::warn!(error = %e, "Invalid AudioSources1 PropertiesProxy target");
                None
            }
        };

        let mut changes = match props_proxy {
            Some(ref p) => p.receive_properties_changed().await.ok(),
            None => None,
        };

        let mut cmd_tick = tokio::time::interval(COMMAND_POLL_INTERVAL);
        let mut fallback_poll = tokio::time::interval(Duration::from_secs(5));

        while running.load(Ordering::Relaxed) {
            tokio::select! {
                _ = cmd_tick.tick() => {
                    for cmd in commands.drain() {
                        execute_source_command(
                            &proxy,
                            shared,
                            cmd,
                            &mut has_initial_snapshot,
                            &mut snapshot_dirty,
                        )
                        .await;
                    }
                }
                maybe_sig = async {
                    match changes.as_mut() {
                        Some(stream) => stream.next().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if maybe_sig.is_none() {
                        break;
                    }
                    match tokio::time::timeout(DBUS_CALL_TIMEOUT, read_sources_snapshot(&proxy)).await {
                        Ok(Ok(snap)) => {
                            publish_audio_sources(shared, snap);
                            has_initial_snapshot = true;
                            snapshot_dirty = false;
                        }
                        Ok(Err(e)) => {
                            tracing::warn!(error = %e, "AudioSources1 snapshot refresh failed after signal");
                            snapshot_dirty = true;
                        }
                        Err(_) => {
                            tracing::warn!("AudioSources1 snapshot refresh timed out after signal");
                            snapshot_dirty = true;
                        }
                    }
                }
                _ = fallback_poll.tick() => {
                    if (!has_initial_snapshot || snapshot_dirty || changes.is_none())
                        && let Ok(Ok(snap)) = tokio::time::timeout(DBUS_CALL_TIMEOUT, read_sources_snapshot(&proxy)).await
                    {
                        publish_audio_sources(shared, snap);
                        has_initial_snapshot = true;
                        snapshot_dirty = false;
                    }
                }
            }
        }
    }
}

async fn execute_source_command(
    proxy: &Proxy<'_>,
    shared: &Arc<Mutex<BtSharedUpdate>>,
    cmd: SourceCommand,
    has_initial_snapshot: &mut bool,
    snapshot_dirty: &mut bool,
) {
    let res = match cmd {
        SourceCommand::SelectSource(id) => tokio::time::timeout(
            DBUS_CALL_TIMEOUT,
            proxy.call_method("SelectSource", &(id.as_ref(),)),
        )
        .await
        .map(|r| r.map(|_| ())),
        SourceCommand::PinSource(pin) => {
            let arg = pin.as_deref().unwrap_or("");
            tokio::time::timeout(DBUS_CALL_TIMEOUT, proxy.call_method("PinSource", &(arg,)))
                .await
                .map(|r| r.map(|_| ()))
        }
    };
    match res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!(error = %e, "AudioSources1 command failed"),
        Err(_) => tracing::warn!("AudioSources1 command timed out; refreshing state"),
    }
    match tokio::time::timeout(DBUS_CALL_TIMEOUT, read_sources_snapshot(proxy)).await {
        Ok(Ok(snap)) => {
            publish_audio_sources(shared, snap);
            *has_initial_snapshot = true;
            *snapshot_dirty = false;
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "AudioSources1 snapshot refresh failed after command");
            *snapshot_dirty = true;
        }
        Err(_) => {
            tracing::warn!("AudioSources1 snapshot refresh timed out after command");
            *snapshot_dirty = true;
        }
    }
}

/// Opens the shared [`StationCache`] (disk-backed in live mode, in-memory when mocked).
#[must_use]
pub fn open_shared_station_cache(mocked: bool) -> Arc<StationCache> {
    if mocked {
        Arc::new(StationCache::in_memory(CACHE_CAPACITY))
    } else {
        let cache = StationCache::at(DEFAULT_STATION_CACHE_DIR).unwrap_or_else(|e| {
            tracing::warn!(
                error = %e,
                path = DEFAULT_STATION_CACHE_DIR,
                "Station cache unavailable; caching resolved names in memory only"
            );
            StationCache::in_memory(CACHE_CAPACITY)
        });
        Arc::new(cache)
    }
}

/// Spawns the MPD monitor and transport worker thread.
///
/// # Errors
/// Returns an [`std::io::Error`] if spawning the OS thread fails.
pub fn spawn_mpd_monitor_worker(
    shared: &Arc<Mutex<BtSharedUpdate>>,
    running: &Arc<AtomicBool>,
    commands: &MpdCommandQueue,
    mocked: bool,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let cache = open_shared_station_cache(mocked);
    let (device, resolver) = if mocked {
        (
            MpdDevice::new_mocked().0,
            StreamArtResolver::new_mocked(StationManifest::default()).0,
        )
    } else {
        let manifest = StationManifest::load_or_default(Path::new(DEFAULT_STATIONS_MANIFEST_PATH));
        (MpdDevice::new(), StreamArtResolver::new(manifest))
    };
    spawn_mpd_monitor_with_cache(shared, running, commands, device, resolver, cache)
}

/// Spawns the MPD monitor worker against an explicit [`MpdDevice`] (useful for tests).
///
/// # Errors
/// Returns an [`std::io::Error`] if spawning the OS thread fails.
pub fn spawn_mpd_monitor_with_device(
    shared: &Arc<Mutex<BtSharedUpdate>>,
    running: &Arc<AtomicBool>,
    commands: &MpdCommandQueue,
    device: MpdDevice,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let resolver = StreamArtResolver::new_mocked(StationManifest::default()).0;
    spawn_mpd_monitor_with_cache(
        shared,
        running,
        commands,
        device,
        resolver,
        Arc::new(StationCache::in_memory(CACHE_CAPACITY)),
    )
}

/// Spawns the MPD monitor worker with explicit [`MpdDevice`] and [`StreamArtResolver`].
///
/// # Errors
/// Returns an [`std::io::Error`] if spawning the OS thread fails.
pub fn spawn_mpd_monitor_with_resolver(
    shared: &Arc<Mutex<BtSharedUpdate>>,
    running: &Arc<AtomicBool>,
    commands: &MpdCommandQueue,
    device: MpdDevice,
    resolver: StreamArtResolver,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    spawn_mpd_monitor_with_cache(
        shared,
        running,
        commands,
        device,
        resolver,
        Arc::new(StationCache::in_memory(CACHE_CAPACITY)),
    )
}

/// Spawns the MPD monitor worker sharing a [`StationCache`] with the playlist browser.
///
/// # Errors
/// Returns an [`std::io::Error`] if spawning the OS thread fails.
pub fn spawn_mpd_monitor_with_cache(
    shared: &Arc<Mutex<BtSharedUpdate>>,
    running: &Arc<AtomicBool>,
    commands: &MpdCommandQueue,
    device: MpdDevice,
    resolver: StreamArtResolver,
    station_cache: Arc<StationCache>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let shared = Arc::clone(shared);
    let running = Arc::clone(running);
    let commands = commands.clone();
    std::thread::Builder::new()
        .name("mpd-monitor".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                tracing::error!("Failed to build tokio runtime for mpd-monitor worker");
                return;
            };
            rt.block_on(run_mpd_worker(
                &device,
                &resolver,
                &station_cache,
                &shared,
                &running,
                &commands,
            ));
        })
}

async fn execute_mpd_command(
    device: &MpdDevice,
    cmd: MpdCommand,
    current_state: MpdPlaybackState,
) -> MpdPlaybackState {
    let (res, next_state) = match cmd {
        MpdCommand::TogglePlayPause => match current_state {
            MpdPlaybackState::Playing => (device.pause().await, MpdPlaybackState::Paused),
            MpdPlaybackState::Paused => (device.resume().await, MpdPlaybackState::Playing),
            MpdPlaybackState::Stopped => (device.play().await, MpdPlaybackState::Playing),
        },
        MpdCommand::Next => (device.next().await, current_state),
        MpdCommand::Previous => (device.previous().await, current_state),
        MpdCommand::Seek(pos) => (device.seek(pos).await, current_state),
        MpdCommand::SetRepeat(en) => (device.set_repeat(en).await, current_state),
        MpdCommand::SetRandom(en) => (device.set_random(en).await, current_state),
    };
    if let Err(e) = res {
        tracing::warn!(error = %e.summary(), ?cmd, "MPD transport command failed");
        current_state
    } else {
        next_state
    }
}

struct ArtTaskOutcome {
    key: MpdArtKey,
    file: Box<str>,
    title: Option<Box<str>>,
    station_name: Option<Box<str>>,
    probed_codec: Option<&'static str>,
    source: speaker_mpd::ArtSource,
    transient_error: bool,
    decoded: Option<(crate::daemon::CoverPixelBuffer, Option<u32>)>,
    decode_failed: bool,
}

struct ArtTracker {
    last_key: Option<MpdArtKey>,
    last_failed: Option<(MpdArtKey, Instant)>,
    in_flight: Option<(MpdArtKey, tokio::task::JoinHandle<ArtTaskOutcome>)>,
}

impl ArtTracker {
    fn new() -> Self {
        Self {
            last_key: None,
            last_failed: None,
            in_flight: None,
        }
    }

    fn cancel_in_flight(&mut self) {
        if let Some((_, handle)) = self.in_flight.take() {
            handle.abort();
        }
    }

    fn reset(&mut self, shared: &Arc<Mutex<BtSharedUpdate>>) {
        self.cancel_in_flight();
        self.last_key = None;
        self.last_failed = None;
        publish_mpd_probed_codec(shared, None);
        publish_mpd_cover(shared, None, None);
    }

    fn schedule_if_needed(
        &mut self,
        device: &MpdDevice,
        resolver: &StreamArtResolver,
        station_cache: &Arc<StationCache>,
        shared: &Arc<Mutex<BtSharedUpdate>>,
        status: &MpdStatus,
    ) {
        let next_track = status.current_track.as_ref().filter(|t| !t.file.is_empty());
        let next_key = next_track.map(MpdArtKey::from_track);
        let (Some(track), Some(key)) = (next_track, next_key) else {
            if self.last_key.is_some() || self.in_flight.is_some() {
                self.reset(shared);
            }
            return;
        };
        if self.last_key.as_ref() == Some(&key)
            || self.in_flight.as_ref().is_some_and(|(k, _)| k == &key)
        {
            return;
        }
        if let Some((failed_key, at)) = &self.last_failed
            && failed_key == &key
            && at.elapsed() < COVER_DECODE_RETRY
        {
            return;
        }
        self.cancel_in_flight();
        let dev = device.clone();
        let res = resolver.clone();
        let cache = Arc::clone(station_cache);
        let tr = track.clone();
        let key_clone = key.clone();
        let handle = tokio::spawn(async move {
            let mut art = res.resolve_for_track(&tr, &dev).await;
            if tr.is_stream_url() {
                if art.source == speaker_mpd::ArtSource::RadioBrowser
                    && let Some(ref bytes) = art.image_bytes
                    && let Some(station) = tr.station_name.as_deref()
                    && !station.trim().is_empty()
                {
                    let identity = speaker_mpd::StationIdentity {
                        display_name: Box::from(station.trim()),
                        image_bytes: Some(bytes.clone()),
                        name_source: StationNameSource::RadioBrowser,
                    };
                    if let Err(err) = Arc::clone(&cache)
                        .put_async(tr.file.as_ref(), identity)
                        .await
                    {
                        tracing::warn!(
                            error = %err,
                            url = %tr.file,
                            "Failed to persist station identity cache entry"
                        );
                    }
                } else if matches!(
                    art.source,
                    speaker_mpd::ArtSource::DefaultLogo | speaker_mpd::ArtSource::None
                ) && let Some(cached) =
                    Arc::clone(&cache).get_async(tr.file.as_ref()).await
                    && let Some(bytes) = cached.image_bytes
                {
                    art.image_bytes = Some(bytes);
                    art.source = speaker_mpd::ArtSource::RadioBrowser;
                }
            }
            let (decoded, decode_failed) = if let Some(bytes) = art.image_bytes {
                match tokio::task::spawn_blocking(move || decode_cover_bytes(&bytes)).await {
                    Ok(Some(buf_seed)) => (Some(buf_seed), false),
                    Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
                    Ok(None) | Err(_) => (None, true),
                }
            } else {
                (None, false)
            };
            ArtTaskOutcome {
                key: key_clone,
                file: tr.file,
                title: tr.title,
                station_name: tr.station_name,
                probed_codec: art.probed_codec,
                source: art.source,
                transient_error: art.transient_error,
                decoded,
                decode_failed,
            }
        });
        self.in_flight = Some((key, handle));
    }

    fn apply_outcome(&mut self, outcome: ArtTaskOutcome, shared: &Arc<Mutex<BtSharedUpdate>>) {
        publish_mpd_probed_codec(shared, outcome.probed_codec);
        if let Some((buf, seed)) = outcome.decoded {
            self.last_key = Some(outcome.key);
            self.last_failed = None;
            tracing::info!(
                file = %outcome.file,
                title = ?outcome.title,
                station = ?outcome.station_name,
                source = ?outcome.source,
                probed_codec = ?outcome.probed_codec,
                "MPD cover art resolved"
            );
            publish_mpd_cover(shared, Some(buf), seed);
        } else if outcome.decode_failed || outcome.transient_error {
            self.last_failed = Some((outcome.key, Instant::now()));
            tracing::info!(
                file = %outcome.file,
                source = ?outcome.source,
                decode_failed = outcome.decode_failed,
                transient_error = outcome.transient_error,
                "MPD cover art probe/decode failed; will retry"
            );
        } else {
            self.last_key = Some(outcome.key);
            self.last_failed = None;
            tracing::info!(
                file = %outcome.file,
                title = ?outcome.title,
                station = ?outcome.station_name,
                source = ?outcome.source,
                probed_codec = ?outcome.probed_codec,
                "MPD cover art unavailable for track"
            );
            publish_mpd_cover(shared, None, None);
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "MPD reconnect and select! event loop"
)]
async fn run_mpd_worker(
    device: &MpdDevice,
    resolver: &StreamArtResolver,
    station_cache: &Arc<StationCache>,
    shared: &Arc<Mutex<BtSharedUpdate>>,
    running: &Arc<AtomicBool>,
    commands: &MpdCommandQueue,
) {
    let mut backoff = Duration::from_secs(1);
    let mut last_status: Option<MpdStatus> = None;
    let mut art = ArtTracker::new();

    while running.load(Ordering::Relaxed) {
        let mut events = match device.subscribe_events().await {
            Ok(ev) => {
                backoff = Duration::from_secs(1);
                Some(ev)
            }
            Err(e) => {
                tracing::debug!(
                    error = %e.summary(),
                    backoff_ms = backoff.as_millis() as u64,
                    "MPD unavailable; retrying mpd-monitor connection"
                );
                None
            }
        };

        if events.is_none() {
            // Publish an idle/stopped snapshot when MPD drops so the UI does
            // not keep showing a playing track for an unreachable server.
            if let Some(prev) = last_status.take() {
                art.reset(shared);
                publish_mpd_status(
                    shared,
                    MpdStatus {
                        state: MpdPlaybackState::Stopped,
                        elapsed: None,
                        duration: None,
                        current_track: None,
                        bitrate_kbps: None,
                        sample_rate_hz: None,
                        bit_depth: None,
                        channels: None,
                        ..prev
                    },
                );
            }
            // Drain any stale queued commands while disconnected, then wait.
            let _ = commands.drain();
            sleep_async_interruptible(backoff, running).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }

        if let Ok(st) = device.read_status().await {
            art.schedule_if_needed(device, resolver, station_cache, shared, &st);
            publish_mpd_status(shared, st.clone());
            last_status = Some(st);
        }

        let mut cmd_tick = tokio::time::interval(COMMAND_POLL_INTERVAL);
        let mut pos_tick = tokio::time::interval(PLAYING_POSITION_TICK);

        while running.load(Ordering::Relaxed) {
            tokio::select! {
                _ = cmd_tick.tick() => {
                    let pending = commands.drain();
                    if !pending.is_empty() {
                        let mut cur_state = last_status
                            .as_ref()
                            .map_or(MpdPlaybackState::Stopped, |s| s.state);
                        for cmd in pending {
                            cur_state = execute_mpd_command(device, cmd, cur_state).await;
                        }
                        if let Ok(st) = device.read_status().await {
                            art.schedule_if_needed(device, resolver, station_cache, shared, &st);
                            publish_mpd_status(shared, st.clone());
                            last_status = Some(st);
                        }
                    }
                }
                _ = pos_tick.tick() => {
                    let retry_due = art
                        .last_failed
                        .as_ref()
                        .is_some_and(|(_, at)| at.elapsed() >= COVER_DECODE_RETRY);
                    let should_poll = last_status.as_ref().is_none_or(|s| {
                        matches!(s.state, MpdPlaybackState::Playing) || retry_due
                    });
                    if should_poll && let Ok(st) = device.read_status().await {
                        if last_status.as_ref() != Some(&st) || retry_due {
                            art.schedule_if_needed(device, resolver, station_cache, shared, &st);
                        }
                        if last_status.as_ref() != Some(&st) {
                            publish_mpd_status(shared, st.clone());
                            last_status = Some(st);
                        }
                    }
                }
                art_done = async {
                    match art.in_flight.as_mut() {
                        Some((_, handle)) => Some(handle.await),
                        None => std::future::pending().await,
                    }
                } => {
                    art.in_flight = None;
                    if let Some(res) = art_done {
                        match res {
                            Ok(outcome) => art.apply_outcome(outcome, shared),
                            Err(err) if err.is_panic() => {
                                std::panic::resume_unwind(err.into_panic());
                            }
                            Err(_) => {}
                        }
                    }
                }
                ev = async {
                    match events.as_mut() {
                        Some(stream) => stream.recv().await,
                        None => None,
                    }
                } => {
                    match ev {
                        Some(speaker_mpd::MpdEvent::Disconnected(reason)) => {
                            tracing::debug!(reason = %reason, "MPD event stream disconnected");
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            break;
                        }
                        Some(speaker_mpd::MpdEvent::SubsystemChanged(_)) => {
                            if let Ok(st) = device.read_status().await {
                                art.schedule_if_needed(device, resolver, station_cache, shared, &st);
                                publish_mpd_status(shared, st.clone());
                                last_status = Some(st);
                            }
                        }
                        None => {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            break;
                        }
                    }
                }
            }
        }
    }
}

/// Joins a background worker thread, re-raising any panic (`M-PANIC-ON-BUG`).
pub fn join_worker(res: std::io::Result<std::thread::JoinHandle<()>>, label: &str) {
    match res {
        Ok(handle) => {
            if let Err(panic) = handle.join() {
                std::panic::resume_unwind(panic);
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, worker = label, "Worker thread could not be started");
        }
    }
}

/// Spawns the playlist browser worker thread.
///
/// # Errors
/// Returns an [`std::io::Error`] only if spawning the OS thread fails. A
/// cache-open failure is logged and falls back to in-memory mode.
pub fn spawn_playlist_worker(
    shared: Arc<Mutex<BtSharedUpdate>>,
    running: Arc<AtomicBool>,
    commands: &crate::ui::PlaylistCommandQueue,
    mocked: bool,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let (device, resolver, cache) = if mocked {
        let (device, _) = MpdDevice::new_mocked();
        let (resolver, _) = StreamArtResolver::new_mocked(StationManifest::default());
        // Mock sessions stay disk-free: no stale index across runs and no
        // temp directory left behind. Tests that need persistence inject
        // their own `StationCache` via `spawn_playlist_worker_with_resources`.
        let cache = StationCache::in_memory(CACHE_CAPACITY);
        (device, resolver, cache)
    } else {
        let manifest = StationManifest::load_or_default(Path::new(DEFAULT_STATIONS_MANIFEST_PATH));
        let cache_result = StationCache::at(DEFAULT_STATION_CACHE_DIR);
        let cache_mode = if cache_result.is_ok() {
            "disk"
        } else {
            "memory"
        };
        let cache = cache_result.unwrap_or_else(|e| {
            tracing::warn!(
                error = %e,
                path = DEFAULT_STATION_CACHE_DIR,
                "Station cache unavailable; caching resolved names in memory only"
            );
            StationCache::in_memory(CACHE_CAPACITY)
        });
        tracing::info!(
            manifest = DEFAULT_STATIONS_MANIFEST_PATH,
            cache_dir = DEFAULT_STATION_CACHE_DIR,
            cache_mode,
            "Playlist browser configured"
        );
        (MpdDevice::new(), StreamArtResolver::new(manifest), cache)
    };
    spawn_playlist_worker_with_resources(shared, running, commands, device, resolver, cache)
}

/// Spawns the playlist browser worker with explicit resources (useful for tests).
///
/// # Errors
/// Returns an [`std::io::Error`] if spawning the OS thread fails.
pub fn spawn_playlist_worker_with_resources(
    shared: Arc<Mutex<BtSharedUpdate>>,
    running: Arc<AtomicBool>,
    commands: &crate::ui::PlaylistCommandQueue,
    device: MpdDevice,
    resolver: StreamArtResolver,
    cache: StationCache,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    spawn_playlist_worker_with_shared_cache(
        shared,
        running,
        commands,
        device,
        resolver,
        Arc::new(cache),
    )
}

/// Spawns the playlist browser worker sharing an [`Arc<StationCache>`].
///
/// # Errors
/// Returns an [`std::io::Error`] if spawning the OS thread fails.
#[expect(
    clippy::needless_pass_by_value,
    reason = "Owned Arc required for thread spawn"
)]
pub fn spawn_playlist_worker_with_shared_cache(
    shared: Arc<Mutex<BtSharedUpdate>>,
    running: Arc<AtomicBool>,
    commands: &crate::ui::PlaylistCommandQueue,
    device: MpdDevice,
    resolver: StreamArtResolver,
    cache: Arc<StationCache>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let commands = commands.clone();
    let running = Arc::clone(&running);
    std::thread::Builder::new()
        .name("playlist-browser".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                tracing::error!("Failed to build tokio runtime for playlist-browser worker");
                return;
            };
            rt.block_on(run_playlist_worker(
                &device, &resolver, cache, shared, running, &commands,
            ));
        })
}

/// Command-loop cadence for the playlist worker.
///
/// 50 ms matches `COMMAND_POLL_INTERVAL` used by the other source workers and
/// the render-thread sync timer, so command drains and state publishes stay on
/// the same cadence. Lower values wake the Pi 3 more often without user-visible
/// benefit; higher values add browse-command latency.
const PLAYLIST_CMD_POLL: Duration = Duration::from_millis(50);
/// Maximum number of station thumbnails resolved concurrently.
///
/// 3 bounds simultaneous HTTP/disk art work on the Pi 3's single-core async
/// runtime and flash-backed cache; a larger batch can saturate the network and
/// starve the 50 ms command loop when a playlist has many stations.
const THUMB_BATCH_SIZE: usize = 3;

#[expect(
    clippy::too_many_lines,
    reason = "Worker event loop handles all playlist commands in one function"
)]
async fn run_playlist_worker(
    device: &MpdDevice,
    resolver: &StreamArtResolver,
    cache: Arc<StationCache>,
    shared: Arc<Mutex<BtSharedUpdate>>,
    running: Arc<AtomicBool>,
    commands: &crate::ui::PlaylistCommandQueue,
) {
    tracing::info!("Playlist browser worker started");

    // Supervised thumbnail batch: a superseded batch is aborted (not awaited)
    // so a slow art waterfall cannot delay the next browse; the handle is still
    // awaited to re-raise any panic already observed (M-PANIC-ON-BUG). The
    // active batch is awaited on shutdown.
    let mut batch_handle: Option<tokio::task::JoinHandle<()>> = None;

    while running.load(Ordering::Relaxed) {
        if batch_handle
            .as_ref()
            .is_some_and(tokio::task::JoinHandle::is_finished)
            && let Some(handle) = batch_handle.take()
        {
            await_thumbnail_task(handle).await;
        }

        // Drain pending commands.
        let pending = commands.drain();
        for cmd in pending {
            let shared = Arc::clone(&shared);
            // Generation of the command being handled. Every publish below is
            // stamped with it, so there is no cross-command state to carry.
            let generation: u64;
            match cmd {
                crate::ui::PlaylistCommand::ListPlaylists {
                    generation: gen_num,
                } => {
                    generation = gen_num;
                    publish_playlist(
                        &shared,
                        crate::ui::PlaylistSharedUpdate {
                            generation,
                            status: crate::ui::BrowseStatus::Loading,
                            ..Default::default()
                        },
                    );
                    match device.list_playlists().await {
                        Ok(lists) => {
                            // Names are already known: publish the rows at
                            // once with blank subtitles. A slow/failing count
                            // probe must never keep the whole level behind
                            // `Loading`. Counts still arrive in ONE MPD
                            // command list, so the bounded follow-up publish
                            // cannot become P sequential timeouts.
                            let make_rows =
                                |counts: Option<&[usize]>| -> Vec<crate::ui::PlaylistRow> {
                                    lists
                                        .iter()
                                        .enumerate()
                                        .map(|(idx, p)| {
                                            let count = counts.and_then(|c| c.get(idx).copied());
                                            crate::ui::PlaylistRow {
                                                name: slint::SharedString::from(p.name().as_str()),
                                                display_name: slint::SharedString::from(
                                                    p.display_name(),
                                                ),
                                                subtitle: crate::ui::station_count_label(count),
                                            }
                                        })
                                        .collect()
                                };
                            publish_playlist(
                                &shared,
                                crate::ui::PlaylistSharedUpdate {
                                    generation,
                                    playlists: Some(make_rows(None)),
                                    status: crate::ui::BrowseStatus::Ready,
                                    ..Default::default()
                                },
                            );

                            let names: Vec<_> = lists.iter().map(|p| p.name().clone()).collect();
                            match device.list_playlist_counts(&names).await {
                                Ok(counts) => {
                                    publish_playlist(
                                        &shared,
                                        crate::ui::PlaylistSharedUpdate {
                                            generation,
                                            playlists: Some(make_rows(Some(&counts))),
                                            status: crate::ui::BrowseStatus::Ready,
                                            ..Default::default()
                                        },
                                    );
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        error = %e.summary(),
                                        "Failed to batch playlist station counts; keeping blank subtitles"
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(error = %e.summary(), "Failed to list playlists");
                            publish_playlist(
                                &shared,
                                crate::ui::PlaylistSharedUpdate {
                                    generation,
                                    status: crate::ui::BrowseStatus::Error,
                                    ..Default::default()
                                },
                            );
                        }
                    }
                }
                crate::ui::PlaylistCommand::OpenPlaylist {
                    generation: gen_num,
                    name,
                    ..
                } => {
                    generation = gen_num;

                    publish_playlist(
                        &shared,
                        crate::ui::PlaylistSharedUpdate {
                            generation,
                            status: crate::ui::BrowseStatus::Loading,
                            ..Default::default()
                        },
                    );
                    let playlist_name = match speaker_mpd::PlaylistName::new(name.as_str()) {
                        Ok(n) => n,
                        Err(e) => {
                            tracing::warn!(error = %e.summary(), "Invalid playlist name");
                            publish_playlist(
                                &shared,
                                crate::ui::PlaylistSharedUpdate {
                                    generation,
                                    status: crate::ui::BrowseStatus::Error,
                                    ..Default::default()
                                },
                            );
                            continue;
                        }
                    };
                    match device.list_playlist(&playlist_name).await {
                        Ok(entries) => {
                            let station_rows: Vec<crate::ui::StationRow> = entries
                                .iter()
                                .enumerate()
                                .filter_map(|(idx, e)| {
                                    // EXTINF title > cached identity > URI,
                                    // then split the trailing "(FLAC)" /
                                    // "(ICY MP3)" info out of the displayed
                                    // name into the row's subtitle. A title
                                    // that is itself a URL is NOT a human
                                    // label, so it takes the identity
                                    // waterfall just like a missing title.
                                    let title = e.title().filter(|t| !speaker_mpd::is_url_like(t));
                                    let resolved_name: String = title.map_or_else(
                                        || {
                                            // Name-only lookup: the thumbnail
                                            // task reads the blob later. Never
                                            // pay a 4 MiB disk read just to
                                            // discard the bytes (M-THROUGHPUT).
                                            if let Some(name) = cache.get_name(e.uri()) {
                                                name.to_string()
                                            } else {
                                                // Never render the raw stream URL:
                                                // the hostname is the first
                                                // human-readable fallback.
                                                speaker_mpd::host_display(e.uri()).to_string()
                                            }
                                        },
                                        ToString::to_string,
                                    );
                                    let (name, info) =
                                        speaker_mpd::split_station_label(&resolved_name);
                                    let Ok(index) = i32::try_from(idx) else {
                                        tracing::warn!(
                                            index = idx,
                                            "Playlist row index exceeds i32; skipping"
                                        );
                                        return None;
                                    };
                                    Some(crate::ui::StationRow {
                                        name: slint::SharedString::from(name.as_ref()),
                                        subtitle: slint::SharedString::from(
                                            info.as_deref().unwrap_or(""),
                                        ),
                                        art: None,
                                        is_playing: false,
                                        index,
                                    })
                                })
                                .collect();
                            // Highlight the station that is actually playing
                            // (MpdStatus.current_track.file), if MPD reports
                            // one. A status hiccup must not fail the browse.
                            let playing_uri = device
                                .read_status()
                                .await
                                .ok()
                                .and_then(|status| status.current_track)
                                .map(|track| track.file.into_string());
                            let playing = playing_uri
                                .as_deref()
                                .and_then(|uri| entries.iter().position(|e| e.uri() == uri))
                                .and_then(|idx| u32::try_from(idx).ok())
                                .map(|idx| (name.clone(), idx));
                            publish_playlist(
                                &shared,
                                crate::ui::PlaylistSharedUpdate {
                                    generation,
                                    stations: Some((name.clone(), station_rows)),
                                    status: crate::ui::BrowseStatus::Ready,
                                    playing,
                                    ..Default::default()
                                },
                            );
                            // Kick off thumbnail resolution in batches.
                            let resolver = resolver.clone();
                            let cache = Arc::clone(&cache);
                            let shared = Arc::clone(&shared);
                            let gen_num = generation;
                            let entries = entries.clone();
                            if let Some(handle) = batch_handle.take() {
                                handle.abort();
                                await_thumbnail_task(handle).await;
                            }
                            let running = Arc::clone(&running);
                            batch_handle = Some(tokio::spawn(async move {
                                resolve_station_thumbnails_batch(
                                    &resolver, cache, shared, running, gen_num, entries,
                                )
                                .await;
                            }));
                        }
                        Err(e) => {
                            tracing::warn!(error = %e.summary(), playlist = %name, "Failed to list playlist");
                            publish_playlist(
                                &shared,
                                crate::ui::PlaylistSharedUpdate {
                                    generation,
                                    status: crate::ui::BrowseStatus::Error,
                                    ..Default::default()
                                },
                            );
                        }
                    }
                }
                crate::ui::PlaylistCommand::PlayStation {
                    generation: gen_num,
                    name,
                    index,
                } => {
                    let playlist_name = match speaker_mpd::PlaylistName::new(name.as_str()) {
                        Ok(n) => n,
                        Err(e) => {
                            tracing::warn!(error = %e.summary(), "Invalid playlist name for play");
                            publish_playlist(
                                &shared,
                                crate::ui::PlaylistSharedUpdate {
                                    generation: gen_num,
                                    status: crate::ui::BrowseStatus::Error,
                                    error_text: Some(e.summary().into()),
                                    ..Default::default()
                                },
                            );
                            continue;
                        }
                    };
                    match device.play_playlist_at(&playlist_name, index).await {
                        Ok(()) => {
                            tracing::info!(playlist = %name, index, "Playlist station started");
                            publish_playlist(
                                &shared,
                                crate::ui::PlaylistSharedUpdate {
                                    generation: gen_num,
                                    close_browser: true,
                                    ..Default::default()
                                },
                            );
                        }
                        Err(e) => {
                            tracing::warn!(error = %e.summary(), playlist = %name, index, "Failed to play playlist station");
                            publish_playlist(
                                &shared,
                                crate::ui::PlaylistSharedUpdate {
                                    generation: gen_num,
                                    status: crate::ui::BrowseStatus::Error,
                                    error_text: Some(e.summary().into()),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                }
            }
        }

        // Small sleep to avoid busy-looping when no commands.
        tokio::time::sleep(PLAYLIST_CMD_POLL).await;
    }

    if let Some(handle) = batch_handle {
        await_thumbnail_task(handle).await;
    }
    tracing::info!("Playlist browser worker stopped");
}

#[expect(
    clippy::too_many_lines,
    reason = "bounded per-entry waterfall with cache and publish branches"
)]
async fn resolve_station_thumbnails_batch(
    resolver: &StreamArtResolver,
    cache: Arc<StationCache>,
    shared: Arc<Mutex<BtSharedUpdate>>,
    running: Arc<AtomicBool>,
    generation: u64,
    entries: Vec<speaker_mpd::PlaylistEntry>,
) {
    // Resolve identity + art for each entry with bounded concurrency
    let mut handles = Vec::new();
    for (idx, entry) in entries.into_iter().enumerate() {
        // Shutdown must not walk a 100-station waterfall: stop spawning new
        // entries and leave only the bounded in-flight tasks to be awaited.
        if !running.load(Ordering::Relaxed) {
            tracing::debug!(generation, "Stopping thumbnail batch during shutdown");
            break;
        }
        // Extract owned URL before spawning task to avoid lifetime issues
        let url = entry.uri().to_string();
        // A URL masquerading as an EXTINF title is not a human label: treat
        // it as absent so the resolved identity is published to the row.
        let entry_title = entry
            .title()
            .filter(|t| !speaker_mpd::is_url_like(t))
            .map(Box::<str>::from);
        let resolver = resolver.clone();
        let cache = Arc::clone(&cache);
        let shared = Arc::clone(&shared);
        let handle = tokio::spawn(async move {
            // Cache hit with decodable art: publish it at once. A hit with a
            // name only, OR with a blob that fails to decode, must still run
            // the art-retry waterfall so one bad fetch is not permanent
            // (M-ART-RETRY). Blob I/O is offloaded by `get_async`/`put_async`.
            if let Some(cached) = Arc::clone(&cache).get_async(&url).await {
                if let Some(bytes) = cached.image_bytes.clone() {
                    if let Some((buf, _seed)) = decode_cover_image(bytes).await {
                        publish_playlist(
                            &shared,
                            crate::ui::PlaylistSharedUpdate {
                                generation,
                                images: vec![(idx, buf)],
                                ..Default::default()
                            },
                        );
                        return;
                    }
                    tracing::warn!(
                        url = %url,
                        "Cached station art failed to decode; retrying waterfall"
                    );
                    // Fall through using `cached.display_name`, never return.
                }
                let art_name = entry_title
                    .as_deref()
                    .unwrap_or(cached.display_name.as_ref());
                let art = resolver.resolve_art_for_url(&url, Some(art_name)).await;
                let generic = is_generic_art_source(art.source);
                // A generic fallback must never become a permanent cached
                // station logo. Give the by-URL identity lookup a chance to
                // supply a real favicon that appeared since the first browse.
                let favicon = if generic {
                    resolver.resolve_station_identity(&url).await.image_bytes
                } else {
                    None
                };
                let art_bytes = favicon.clone().or_else(|| art.image_bytes.clone());
                let decoded = if let Some(bytes) = art_bytes.clone()
                    && let Some((buf, _seed)) = decode_cover_image(bytes).await
                {
                    publish_playlist(
                        &shared,
                        crate::ui::PlaylistSharedUpdate {
                            generation,
                            images: vec![(idx, buf)],
                            ..Default::default()
                        },
                    );
                    true
                } else {
                    false
                };
                // Persist only station-specific art that actually decodes;
                // committing a bad blob would strand this station forever.
                if decoded
                    && (favicon.is_some() || !generic)
                    && let Some(bytes) = art_bytes
                {
                    let mut refreshed = cached;
                    refreshed.image_bytes = Some(bytes);
                    if let Err(e) = Arc::clone(&cache).put_async(&url, refreshed).await {
                        tracing::warn!(error = %e, url = %url, "Failed to cache retried station art");
                    }
                }
                return;
            }

            // Cache miss: resolve identity + art
            let identity = resolver.resolve_station_identity(&url).await;
            // Prefer the EXTINF title for name-keyed art lookups; the
            // hostname fallback would miss station-name-indexed logos.
            let art_name = entry_title
                .as_deref()
                .unwrap_or(identity.display_name.as_ref());
            let art = resolver.resolve_art_for_url(&url, Some(art_name)).await;
            // Radio-Browser's by-URL lookup already downloads the station
            // favicon into `identity.image_bytes`. Do not throw it away when
            // the by-name logo lookup misses. A generic fallback (default
            // logo / no art) may be displayed, but must NEVER be cached as
            // station art: the cache-hit path would then publish it forever
            // and never retry the waterfall when real art appears.
            let generic = is_generic_art_source(art.source);
            let station_art = if generic {
                identity.image_bytes.clone()
            } else {
                art.image_bytes.clone()
            };
            let art_bytes = station_art.clone().or_else(|| art.image_bytes.clone());

            // Decode BEFORE persisting: a payload that passes fetch guards
            // but fails decoding (truncated body, HTML with image MIME) must
            // never be committed as station art (M-ART-RETRY).
            let decoded = if let Some(bytes) = art_bytes {
                decode_cover_image(bytes).await.map(|(buf, _seed)| buf)
            } else {
                None
            };

            // Persist the resolved identity even when there is no usable art:
            // the human name is the valuable offline result. A generic or
            // undecodable logo is deliberately stored as `None` so the next
            // browse serves the name from cache and retries only the art
            // waterfall (M-ART-RETRY). Hostname fallbacks gain nothing from
            // persistence and must stay retryable.
            let mut identity_to_cache = identity.clone();
            if decoded.is_some()
                && let Some(bytes) = station_art
            {
                identity_to_cache.image_bytes = Some(bytes);
            } else {
                identity_to_cache.image_bytes = None;
            }
            if identity_to_cache.name_source != StationNameSource::FallbackHost
                && let Err(e) = Arc::clone(&cache).put_async(&url, identity_to_cache).await
            {
                tracing::warn!(error = %e, url = %url, "Failed to cache station identity");
            }

            // A titleless row started with the hostname; replace it with the
            // resolved human name in the same delta as its thumbnail.
            let mut delta = crate::ui::PlaylistSharedUpdate {
                generation,
                ..Default::default()
            };
            if entry_title.is_none() && identity.name_source != StationNameSource::FallbackHost {
                delta.names.push((
                    idx,
                    slint::SharedString::from(identity.display_name.as_ref()),
                ));
            }

            if let Some(buf) = decoded {
                delta.images.push((idx, buf));
            }
            if !delta.names.is_empty() || !delta.images.is_empty() {
                publish_playlist(&shared, delta);
            }
        });
        handles.push(handle);

        // Limit concurrency
        if handles.len() >= THUMB_BATCH_SIZE {
            for h in handles.drain(..) {
                await_thumbnail_task(h).await;
            }
        }
    }
    // Wait for remaining
    for h in handles {
        await_thumbnail_task(h).await;
    }
}

/// True for art tiers that are generic fallbacks rather than station art.
/// These may be rendered for immediate feedback but must never be persisted
/// as a station logo (M-ART-RETRY).
fn is_generic_art_source(source: ArtSource) -> bool {
    matches!(source, ArtSource::DefaultLogo | ArtSource::None)
}

/// Waits for one thumbnail task, re-raising worker panics (M-PANIC-ON-BUG).
async fn await_thumbnail_task(handle: tokio::task::JoinHandle<()>) {
    if let Err(err) = handle.await
        && err.is_panic()
    {
        std::panic::resume_unwind(err.into_panic());
    }
}

/// Decodes a station logo off-thread, re-raising a decoder panic rather than
/// swallowing the `JoinError` (M-PANIC-ON-BUG).
async fn decode_cover_image(
    bytes: Vec<u8>,
) -> Option<(crate::daemon::CoverPixelBuffer, Option<u32>)> {
    match tokio::task::spawn_blocking(move || crate::daemon::decode_cover_bytes(&bytes)).await {
        Ok(decoded) => decoded,
        Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
        Err(_) => None,
    }
}
