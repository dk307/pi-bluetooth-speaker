#![cfg(feature = "ui")]
//! Integration tests for source-agnostic Now Playing abstraction, MPD
//! capabilities (seek, repeat, random, album art), and `AudioSources1` switching.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::poll_until;
use screen_manager::daemon::{BtSharedUpdate, apply_shared_bt_state};
use screen_manager::ui::sources_worker::{
    join_worker, spawn_audio_sources_worker, spawn_mpd_monitor_with_cache,
    spawn_mpd_monitor_with_device, spawn_mpd_monitor_with_resolver,
};
use screen_manager::ui::{
    AppShell, AudioSourceEntry, AudioSourcesState, Framebuffer, MainWindow, MediaSourceKind,
    MpdCommand, MpdCommandQueue, NowPlayingSnapshot, SOURCE_ID_BLUETOOTH, SOURCE_ID_MPD,
    SourceCommand, SourceCommandQueue,
};
use speaker_bluetooth::{BtPlaybackState, TransportCommand, TransportCommandQueue};
use speaker_common::diag::ScopedTempDir;
use speaker_mpd::{
    ArtSource, MpdDevice, MpdEvent, MpdMockCommand, MpdPlaybackState, MpdSubsystem, MpdTrack,
    StationCache, StationIdentity, StationManifest, StationNameSource, StreamArtResolver,
    StreamArtResult,
};

fn make_shell() -> (AppShell, Framebuffer) {
    let fb = Framebuffer::new_mocked().0;
    let _platform = fb.init_platform().expect("platform init");
    let shell = AppShell::new(MainWindow::new().expect("MainWindow"));
    (shell, fb)
}

fn minimal_png_bytes() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([220, 40, 80, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}

#[test]
fn now_playing_snapshot_maps_bluetooth_and_mpd_capabilities() {
    let bt = BtPlaybackState {
        title: "Blue Song".into(),
        artist: "Blue Artist".into(),
        album: "Blue Album".into(),
        status: "playing".into(),
        position_ms: 15_000,
        duration_ms: 120_000,
        device_name: "Pixel 8".into(),
        ..BtPlaybackState::default()
    };
    let bt_snap = NowPlayingSnapshot::from_bluetooth(&bt);
    assert_eq!(bt_snap.source, MediaSourceKind::Bluetooth);
    assert_eq!(bt_snap.source_label.as_ref(), "Pixel 8");
    assert!(bt_snap.capabilities.can_play_pause);
    assert!(!bt_snap.capabilities.can_seek);
    assert!(!bt_snap.capabilities.can_repeat);
    assert!(!bt_snap.capabilities.can_random);

    let (mpd, mock) = MpdDevice::new_mocked();
    mock.set_state(MpdPlaybackState::Playing);
    mock.set_repeat(true);
    mock.set_random(true);
    mock.set_audio_format(Some((44_100, 16, 2)));
    mock.set_track(
        Some(MpdTrack {
            file: "jazz/autumn.flac".into(),
            title: None,
            artist: Some("Bill Evans".into()),
            album: Some("Portrait in Jazz".into()),
            station_name: None,
            duration: Some(Duration::from_secs(240)),
        }),
        Some(Duration::from_secs(60)),
        Some(Duration::from_secs(240)),
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let status = rt.block_on(mpd.read_status()).unwrap();
    let mpd_snap = NowPlayingSnapshot::from_mpd(&status);
    assert_eq!(mpd_snap.source, MediaSourceKind::Mpd);
    assert_eq!(mpd_snap.title.as_ref(), "autumn.flac");
    assert_eq!(mpd_snap.artist.as_ref(), "Bill Evans");
    assert!(mpd_snap.capabilities.can_play_pause);
    assert!(mpd_snap.capabilities.can_seek);
    assert!(mpd_snap.capabilities.can_repeat);
    assert!(mpd_snap.capabilities.can_random);
    assert_eq!(
        mpd_snap.stream_info.as_ref().map(|s| s.codec.as_ref()),
        Some("FLAC")
    );
    let stream_track = MpdTrack {
        file: "https://stream.example.com/jazz.aac?quality=high".into(),
        title: Some("Jazz FM".into()),
        ..MpdTrack::default()
    };
    assert_eq!(stream_track.codec_label(), "AAC");
}

#[expect(clippy::too_many_lines, reason = "end-to-end source switch test")]
#[test]
fn shell_routes_transport_and_preserves_per_source_state_across_switches() {
    let (shell, _fb) = make_shell();
    let bt_queue = TransportCommandQueue::new();
    let mpd_queue = MpdCommandQueue::new();
    let source_queue = SourceCommandQueue::new();

    shell.wire_bluetooth_transport(&bt_queue);
    shell.wire_mpd_transport(&mpd_queue);
    shell.wire_source_commands(&source_queue);

    // Seed Bluetooth playback and cover art.
    shell.apply_bluetooth_playback(&BtPlaybackState {
        title: "BT Track".into(),
        artist: "BT Artist".into(),
        status: "playing".into(),
        position_ms: 10_000,
        duration_ms: 100_000,
        device_name: "Phone".into(),
        ..BtPlaybackState::default()
    });
    let bt_buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(4, 4);
    shell.set_cover_image(slint::Image::from_rgba8(bt_buf));
    assert!(shell.window().get_has_cover_art());
    assert!(!shell.window().get_seekable());

    // Transport action while Bluetooth is active goes to Bluetooth queue.
    shell.window().invoke_next_track();
    assert_eq!(bt_queue.drain(), vec![TransportCommand::NextTrack]);
    assert_eq!(mpd_queue.drain(), Vec::new());

    // Seed MPD status while Bluetooth is still active (must not overwrite BT UI).
    let (mpd, mock) = MpdDevice::new_mocked();
    mock.set_state(MpdPlaybackState::Paused);
    mock.set_repeat(true);
    mock.set_audio_format(Some((44_100, 16, 2)));
    mock.set_track(
        Some(MpdTrack {
            file: "rock/song.flac".into(),
            title: Some("MPD Song".into()),
            artist: Some("MPD Artist".into()),
            album: Some("MPD Album".into()),
            station_name: None,
            duration: Some(Duration::from_secs(200)),
        }),
        Some(Duration::from_secs(50)),
        Some(Duration::from_secs(200)),
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mpd_status = rt.block_on(mpd.read_status()).unwrap();
    shell.apply_mpd_playback(&mpd_status);
    assert_eq!(shell.window().get_track_title().as_str(), "BT Track");

    // Switch active source to MPD via AudioSourcesState.
    shell.apply_audio_sources(&AudioSourcesState {
        active_source: Some(SOURCE_ID_MPD.into()),
        pinned_source: None,
        sources: vec![
            AudioSourceEntry {
                id: SOURCE_ID_BLUETOOTH.into(),
                display_name: "Bluetooth".into(),
                state: "idle".into(),
                sample_rate_hz: 0,
                is_active: false,
            },
            AudioSourceEntry {
                id: SOURCE_ID_MPD.into(),
                display_name: "Music Player".into(),
                state: "streaming".into(),
                sample_rate_hz: 44_100,
                is_active: true,
            },
        ],
    });

    assert_eq!(
        shell.window().get_active_source_id().as_str(),
        SOURCE_ID_MPD
    );
    assert_eq!(shell.window().get_active_source().as_str(), "Music Player");
    assert_eq!(shell.window().get_track_or_device().as_str(), "");
    assert_eq!(shell.window().get_track_title().as_str(), "MPD Song");
    assert!(shell.window().get_seekable());
    assert_eq!(shell.window().get_stream_codec().as_str(), "FLAC");
    assert_eq!(shell.window().get_stream_url().as_str(), "rock/song.flac");
    // A Bluetooth PCM update while MPD is active must NOT overwrite MPD's codec badge.
    shell.apply_pcm_stream(&speaker_bluetooth::BlueAlsaPcm {
        pcm_path: "/org/bluealsa/pcm0".into(),
        device_address: speaker_bluetooth::BtAddress::new([1, 2, 3, 4, 5, 6]),
        resolved_name: "Phone".into(),
        transport: "A2DP-sink".into(),
        running: true,
        selected_codec: "LDAC".into(),
        available_codecs: vec!["LDAC".into()].into_boxed_slice(),
        sampling_rate: 96_000,
        channels: 2,
        format: "S24_LE".into(),
        volume: None,
        volume_percent: None,
        muted: false,
        delay: None,
    });
    assert_eq!(shell.window().get_stream_codec().as_str(), "FLAC");
    // Tapping the codec badge opens the Codec HUD even when MPD is active.
    shell.window().invoke_show_codec_hud();
    assert!(shell.window().get_codec_hud_visible());
    shell.window().invoke_dismiss_codec_hud();
    // MPD has no cover art yet -> Bluetooth cover art must NOT leak onto MPD.
    assert!(!shell.window().get_has_cover_art());

    // Seek and next while MPD is active go to MPD queue.
    shell.window().invoke_seek_to(0.5);
    shell.window().invoke_next_track();
    assert_eq!(
        mpd_queue.drain(),
        vec![MpdCommand::Seek(Duration::from_secs(100)), MpdCommand::Next,]
    );
    assert_eq!(bt_queue.drain(), Vec::new());

    // Requesting a source switch from UI pushes to SourceCommandQueue.
    shell
        .window()
        .invoke_select_audio_source(SOURCE_ID_BLUETOOTH.into());
    assert_eq!(
        source_queue.drain(),
        vec![SourceCommand::SelectSource(SOURCE_ID_BLUETOOTH.into())]
    );

    // Switching back to Bluetooth restores BT track & BT cover art.
    shell.apply_audio_sources(&AudioSourcesState {
        active_source: Some(SOURCE_ID_BLUETOOTH.into()),
        pinned_source: None,
        sources: vec![],
    });
    assert_eq!(shell.window().get_track_title().as_str(), "BT Track");
    assert!(shell.window().get_has_cover_art());
    assert!(!shell.window().get_seekable());
    // Bluetooth's cached stream info is restored and MPD's URL is cleared.
    assert_eq!(shell.window().get_stream_codec().as_str(), "LDAC");
    assert_eq!(shell.window().get_stream_url().as_str(), "");

    // Switching to a source with no stream metadata clears all stream fields.
    shell.apply_audio_sources(&AudioSourcesState {
        active_source: Some("line-in".into()),
        pinned_source: None,
        sources: vec![],
    });
    assert_eq!(shell.window().get_stream_codec().as_str(), "");
    assert_eq!(shell.window().get_stream_url().as_str(), "");
    assert_eq!(shell.window().get_bt_stream_format().as_str(), "—");
}

#[test]
fn mpd_and_audio_sources_workers_publish_and_execute_commands() {
    let (shell, _fb) = make_shell();
    let shared = Arc::new(Mutex::new(BtSharedUpdate::default()));
    let running = Arc::new(AtomicBool::new(true));

    let source_cmds = SourceCommandQueue::new();
    let mpd_cmds = MpdCommandQueue::new();
    let (mpd_dev, mpd_mock) = MpdDevice::new_mocked();
    mpd_mock.set_state(MpdPlaybackState::Playing);
    mpd_mock.set_track(
        Some(MpdTrack {
            file: "albums/cover_test.flac".into(),
            title: Some("Worker Track".into()),
            artist: Some("Worker Artist".into()),
            album: Some("Worker Album".into()),
            station_name: None,
            duration: Some(Duration::from_secs(180)),
        }),
        Some(Duration::from_secs(30)),
        Some(Duration::from_secs(180)),
    );
    mpd_mock.set_album_art("albums/cover_test.flac", Some(minimal_png_bytes()));

    let src_handle = spawn_audio_sources_worker(&shared, &running, &source_cmds, true);
    let mpd_handle = spawn_mpd_monitor_with_device(&shared, &running, &mpd_cmds, mpd_dev);

    // Switch to MPD via mock audio-sources worker and trigger MPD commands.
    source_cmds.push(SourceCommand::SelectSource(SOURCE_ID_MPD.into()));
    mpd_cmds.push(MpdCommand::Seek(Duration::from_secs(90)));
    mpd_cmds.push(MpdCommand::SetRepeat(true));
    mpd_mock.emit_event(MpdEvent::SubsystemChanged(MpdSubsystem::Player));

    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(25));
        apply_shared_bt_state(&shell, &shared);
        if shell.window().get_active_source_id().as_str() == SOURCE_ID_MPD
            && shell.window().get_track_title().as_str() == "Worker Track"
            && shell.window().get_has_cover_art()
        {
            break;
        }
    }

    assert_eq!(
        shell.window().get_active_source_id().as_str(),
        SOURCE_ID_MPD
    );
    assert_eq!(shell.window().get_track_title().as_str(), "Worker Track");
    assert!(shell.window().get_has_cover_art());
    assert!(
        mpd_mock
            .commands()
            .contains(&MpdMockCommand::Seek(Duration::from_secs(90)))
    );
    assert!(
        mpd_mock
            .commands()
            .contains(&MpdMockCommand::SetRepeat(true))
    );

    running.store(false, Ordering::Relaxed);
    join_worker(src_handle, "audio-sources");
    join_worker(mpd_handle, "mpd-monitor");
}

#[test]
fn mpd_stream_reconciles_station_name_icy_title_probed_codec_and_cover_changes() {
    let (shell, _fb) = make_shell();
    let shared = Arc::new(Mutex::new(BtSharedUpdate::default()));
    let running = Arc::new(AtomicBool::new(true));
    let mpd_cmds = MpdCommandQueue::new();
    let source_cmds = SourceCommandQueue::new();

    let (mpd_dev, mpd_mock) = MpdDevice::new_mocked();
    let (resolver, art_mock) = StreamArtResolver::new_mocked(StationManifest::default());
    let stream_url = "https://ice1.somafm.com/groovesalad-stream";

    art_mock.set_stream_probe(
        stream_url,
        StreamArtResult {
            image_bytes: None,
            probed_codec: Some("AAC"),
            source: ArtSource::None,
            ..StreamArtResult::default()
        },
    );
    art_mock.set_track_lookup("Boards of Canada", "Roygbiv", minimal_png_bytes());

    mpd_mock.set_state(MpdPlaybackState::Playing);
    mpd_mock.set_track(
        Some(MpdTrack {
            file: stream_url.into(),
            title: Some("Boards of Canada - Roygbiv".into()),
            artist: None,
            album: None,
            station_name: Some("SomaFM Groove Salad".into()),
            duration: None,
        }),
        Some(Duration::from_secs(12)),
        None,
    );

    let src_handle = spawn_audio_sources_worker(&shared, &running, &source_cmds, true);
    let mpd_handle =
        spawn_mpd_monitor_with_resolver(&shared, &running, &mpd_cmds, mpd_dev, resolver);
    source_cmds.push(SourceCommand::SelectSource(SOURCE_ID_MPD.into()));
    mpd_mock.emit_event(MpdEvent::SubsystemChanged(MpdSubsystem::Player));

    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(25));
        apply_shared_bt_state(&shell, &shared);
        if shell.window().get_active_source_id().as_str() == SOURCE_ID_MPD
            && shell.window().get_track_title().as_str() == "Roygbiv"
            && shell.window().get_has_cover_art()
            && shell.window().get_stream_codec().as_str() == "AAC"
        {
            break;
        }
    }

    assert_eq!(
        shell.window().get_track_or_device().as_str(),
        "SomaFM Groove Salad"
    );
    assert_eq!(
        shell.window().get_track_artist().as_str(),
        "Boards of Canada"
    );
    assert_eq!(shell.window().get_track_title().as_str(), "Roygbiv");
    assert_eq!(shell.window().get_stream_codec().as_str(), "AAC");
    assert!(!shell.window().get_seekable());
    assert!(shell.window().get_has_cover_art());

    running.store(false, Ordering::Relaxed);
    join_worker(src_handle, "audio-sources");
    join_worker(mpd_handle, "mpd-monitor");
}

fn wait_for_shared(
    shared: &Arc<Mutex<BtSharedUpdate>>,
    pred: impl Fn(&BtSharedUpdate) -> bool,
) -> bool {
    poll_until(Duration::from_secs(5), || {
        pred(
            &shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    })
}

fn cover_inner_is_some(update: &BtSharedUpdate) -> bool {
    update.mpd_cover.as_ref().is_some_and(Option::is_some)
}

fn stream_track(file: &str, station_name: Option<&str>) -> MpdTrack {
    MpdTrack {
        file: file.into(),
        title: Some("Some Song".into()),
        artist: Some("Some Artist".into()),
        album: None,
        station_name: station_name.map(Box::from),
        duration: None,
    }
}

fn local_track(file: &str) -> MpdTrack {
    MpdTrack {
        file: file.into(),
        title: Some("Local Song".into()),
        artist: Some("Local Artist".into()),
        album: Some("Local Album".into()),
        station_name: None,
        duration: Some(Duration::from_secs(200)),
    }
}

fn memory_cache() -> Arc<StationCache> {
    Arc::new(StationCache::in_memory(
        std::num::NonZeroUsize::new(16).expect("non-zero capacity"),
    ))
}

/// Disk-backed cache: the in-memory cache is name-only by design (art blobs
/// live on disk), so byte round-trips need a real directory. The returned
/// [`ScopedTempDir`] keeps that directory alive for as long as the cache is
/// usable and removes it on drop.
fn disk_cache(tag: &str) -> (Arc<StationCache>, ScopedTempDir) {
    let dir = ScopedTempDir::try_new(&format!("speaker-{tag}-cache"))
        .expect("create disk station cache directory");
    let cache = Arc::new(StationCache::at(dir.path()).expect("create disk station cache"));
    (cache, dir)
}

#[test]
fn mpd_stream_radiobrowser_art_is_cached_trimmed_and_published() {
    let shared = Arc::new(Mutex::new(BtSharedUpdate::default()));
    let running = Arc::new(AtomicBool::new(true));
    let mpd_cmds = MpdCommandQueue::new();
    let url = "https://ice1.example.com/groovesalad-stream";
    let png = minimal_png_bytes();

    let (mpd_dev, mpd_mock) = MpdDevice::new_mocked();
    let (resolver, art_mock) = StreamArtResolver::new_mocked(StationManifest::default());
    art_mock.set_stream_probe(
        url,
        StreamArtResult {
            image_bytes: Some(png.clone()),
            probed_codec: Some("AAC"),
            source: ArtSource::RadioBrowser,
            ..StreamArtResult::default()
        },
    );
    mpd_mock.set_state(MpdPlaybackState::Playing);
    mpd_mock.set_track(
        Some(stream_track(url, Some("  SomaFM Groove Salad  "))),
        Some(Duration::from_secs(5)),
        None,
    );

    let (cache, _cache_dir) = disk_cache("art-radiobrowser");
    let handle = spawn_mpd_monitor_with_cache(
        &shared,
        &running,
        &mpd_cmds,
        mpd_dev,
        resolver,
        Arc::clone(&cache),
    )
    .expect("spawn mpd monitor");

    assert!(
        wait_for_shared(&shared, cover_inner_is_some),
        "Radio-Browser stream art should be decoded and published"
    );
    let cached = cache
        .get(url)
        .expect("worker must persist the Radio-Browser identity");
    assert_eq!(cached.display_name.as_ref(), "SomaFM Groove Salad");
    assert_eq!(cached.image_bytes.as_ref(), Some(&png));
    assert!(matches!(
        cached.name_source,
        StationNameSource::RadioBrowser
    ));
    assert_eq!(
        shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mpd_probed_codec,
        Some(Some("AAC"))
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "mpd-monitor");
}

#[test]
fn mpd_stream_blank_station_name_skips_identity_cache_put() {
    let shared = Arc::new(Mutex::new(BtSharedUpdate::default()));
    let running = Arc::new(AtomicBool::new(true));
    let mpd_cmds = MpdCommandQueue::new();
    let url = "https://ice2.example.com/blank-stream";

    let (mpd_dev, mpd_mock) = MpdDevice::new_mocked();
    let (resolver, art_mock) = StreamArtResolver::new_mocked(StationManifest::default());
    art_mock.set_stream_probe(
        url,
        StreamArtResult {
            image_bytes: Some(minimal_png_bytes()),
            probed_codec: Some("MP3"),
            source: ArtSource::RadioBrowser,
            ..StreamArtResult::default()
        },
    );
    mpd_mock.set_state(MpdPlaybackState::Playing);
    mpd_mock.set_track(
        Some(stream_track(url, Some("   "))),
        Some(Duration::from_secs(5)),
        None,
    );

    let cache = memory_cache();
    let handle = spawn_mpd_monitor_with_cache(
        &shared,
        &running,
        &mpd_cmds,
        mpd_dev,
        resolver,
        Arc::clone(&cache),
    )
    .expect("spawn mpd monitor");

    assert!(
        wait_for_shared(&shared, cover_inner_is_some),
        "art must still publish when no station identity can be cached"
    );
    assert!(
        cache.get(url).is_none(),
        "blank station name must not produce a cache entry"
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "mpd-monitor");
}

#[test]
fn mpd_stream_art_falls_back_to_cached_bytes_when_probe_has_none() {
    let shared = Arc::new(Mutex::new(BtSharedUpdate::default()));
    let running = Arc::new(AtomicBool::new(true));
    let mpd_cmds = MpdCommandQueue::new();
    let url = "https://ice3.example.com/cached-stream";
    let png = minimal_png_bytes();

    let (mpd_dev, mpd_mock) = MpdDevice::new_mocked();
    let (resolver, art_mock) = StreamArtResolver::new_mocked(StationManifest::default());
    art_mock.set_stream_probe(
        url,
        StreamArtResult {
            image_bytes: None,
            probed_codec: Some("MP3"),
            source: ArtSource::None,
            ..StreamArtResult::default()
        },
    );
    mpd_mock.set_state(MpdPlaybackState::Playing);
    mpd_mock.set_track(
        Some(stream_track(url, None)),
        Some(Duration::from_secs(5)),
        None,
    );

    let (cache, _cache_dir) = disk_cache("art-fallback");
    cache
        .put(
            url,
            StationIdentity {
                display_name: "Cached FM".into(),
                image_bytes: Some(png),
                name_source: StationNameSource::RadioBrowser,
            },
        )
        .expect("seed station cache");
    let handle = spawn_mpd_monitor_with_cache(
        &shared,
        &running,
        &mpd_cmds,
        mpd_dev,
        resolver,
        Arc::clone(&cache),
    )
    .expect("spawn mpd monitor");

    assert!(
        wait_for_shared(&shared, cover_inner_is_some),
        "cached bytes must be decoded and published when the probe returns none"
    );
    assert_eq!(
        shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mpd_probed_codec,
        Some(Some("MP3"))
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "mpd-monitor");
}

#[test]
fn mpd_local_decode_failure_is_gated_within_retry_window() {
    let shared = Arc::new(Mutex::new(BtSharedUpdate::default()));
    let running = Arc::new(AtomicBool::new(true));
    let mpd_cmds = MpdCommandQueue::new();

    let (mpd_dev, mpd_mock) = MpdDevice::new_mocked();
    let (resolver, _art_mock) = StreamArtResolver::new_mocked(StationManifest::default());
    mpd_mock.set_state(MpdPlaybackState::Playing);
    mpd_mock.set_track(
        Some(local_track("albums/bad.flac")),
        Some(Duration::from_secs(5)),
        Some(Duration::from_secs(200)),
    );
    mpd_mock.set_album_art("albums/bad.flac", Some(b"not-a-png".to_vec()));

    let handle = spawn_mpd_monitor_with_cache(
        &shared,
        &running,
        &mpd_cmds,
        mpd_dev,
        resolver,
        memory_cache(),
    )
    .expect("spawn mpd monitor");

    // The probed codec is published for every applied outcome, including a
    // decode failure, so it proves the failed outcome was handled.
    assert!(
        wait_for_shared(&shared, |u| u.mpd_probed_codec == Some(Some("FLAC"))),
        "failed decode outcome should still publish the probed codec"
    );
    assert!(
        shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mpd_cover
            .is_none(),
        "decode failure must not publish a cover"
    );

    // Even with valid bytes now available, the retry gate must suppress a
    // re-decode inside the retry window. Advance elapsed so we observe the
    // monitor actually processing the new Player event before asserting
    // `mpd_cover` remains `None`.
    mpd_mock.set_album_art("albums/bad.flac", Some(minimal_png_bytes()));
    mpd_mock.set_track(
        Some(local_track("albums/bad.flac")),
        Some(Duration::from_secs(6)),
        Some(Duration::from_secs(200)),
    );
    mpd_mock.emit_event(MpdEvent::SubsystemChanged(MpdSubsystem::Player));
    assert!(
        wait_for_shared(&shared, |u| {
            u.mpd_playback
                .as_ref()
                .is_some_and(|s| s.elapsed == Some(Duration::from_secs(6)))
        }),
        "monitor should process the player event within the retry window"
    );
    assert!(
        shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mpd_cover
            .is_none(),
        "retry gate must suppress re-decode within the retry window"
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "mpd-monitor");
}

#[test]
fn mpd_track_stop_resets_previously_published_cover() {
    let shared = Arc::new(Mutex::new(BtSharedUpdate::default()));
    let running = Arc::new(AtomicBool::new(true));
    let mpd_cmds = MpdCommandQueue::new();

    let (mpd_dev, mpd_mock) = MpdDevice::new_mocked();
    let (resolver, _art_mock) = StreamArtResolver::new_mocked(StationManifest::default());
    mpd_mock.set_state(MpdPlaybackState::Playing);
    mpd_mock.set_track(
        Some(local_track("albums/good.flac")),
        Some(Duration::from_secs(5)),
        Some(Duration::from_secs(200)),
    );
    mpd_mock.set_album_art("albums/good.flac", Some(minimal_png_bytes()));

    let handle = spawn_mpd_monitor_with_cache(
        &shared,
        &running,
        &mpd_cmds,
        mpd_dev,
        resolver,
        memory_cache(),
    )
    .expect("spawn mpd monitor");

    assert!(
        wait_for_shared(&shared, cover_inner_is_some),
        "local cover should publish before the stop"
    );

    mpd_mock.set_state(MpdPlaybackState::Stopped);
    mpd_mock.set_track(None, None, None);
    mpd_mock.emit_event(MpdEvent::SubsystemChanged(MpdSubsystem::Player));

    assert!(
        wait_for_shared(&shared, |u| matches!(u.mpd_cover, Some(None))),
        "losing the track must clear the published cover"
    );
    assert_eq!(
        shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mpd_probed_codec,
        Some(None)
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "mpd-monitor");
}

#[test]
fn mpd_stream_art_publishes_even_when_cache_put_fails() {
    let shared = Arc::new(Mutex::new(BtSharedUpdate::default()));
    let running = Arc::new(AtomicBool::new(true));
    let mpd_cmds = MpdCommandQueue::new();
    let url = "https://ice4.example.com/broken-cache-stream";

    let dir = ScopedTempDir::try_new("speaker-art-cache-broken")
        .expect("create disk station cache directory");
    let cache = Arc::new(StationCache::at(dir.path()).expect("create disk station cache"));
    // Make every subsequent cache write fail while keeping the handle usable.
    let _ = std::fs::remove_dir_all(dir.path());

    let (mpd_dev, mpd_mock) = MpdDevice::new_mocked();
    let (resolver, art_mock) = StreamArtResolver::new_mocked(StationManifest::default());
    art_mock.set_stream_probe(
        url,
        StreamArtResult {
            image_bytes: Some(minimal_png_bytes()),
            probed_codec: Some("AAC"),
            source: ArtSource::RadioBrowser,
            ..StreamArtResult::default()
        },
    );
    mpd_mock.set_state(MpdPlaybackState::Playing);
    mpd_mock.set_track(
        Some(stream_track(url, Some("Broken Cache FM"))),
        Some(Duration::from_secs(5)),
        None,
    );

    let handle = spawn_mpd_monitor_with_cache(
        &shared,
        &running,
        &mpd_cmds,
        mpd_dev,
        resolver,
        Arc::clone(&cache),
    )
    .expect("spawn mpd monitor");

    assert!(
        wait_for_shared(&shared, cover_inner_is_some),
        "a best-effort cache failure must not suppress cover publication"
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "mpd-monitor");
}

#[test]
fn usb_audio_snapshot_and_shell_state_transitions() {
    let disc = NowPlayingSnapshot::from_usb_audio("disconnected", 0, 24);
    assert_eq!(disc.source, MediaSourceKind::UsbAudio);
    assert_eq!(disc.title.as_ref(), "Connect USB-C Audio Source");
    assert!(!disc.is_playing);
    assert_eq!(disc.position_ms, screen_manager::ui::UNKNOWN_TIMELINE_MS);
    assert_eq!(disc.duration_ms, screen_manager::ui::UNKNOWN_TIMELINE_MS);
    assert!(disc.stream_info.is_none());
    assert!(!disc.capabilities.can_play_pause);
    assert_eq!(disc.artist.as_ref(), "");

    let conn = NowPlayingSnapshot::from_usb_audio("connected", 0, 24);
    assert_eq!(conn.title.as_ref(), "USB Audio Connected — Ready");
    assert_eq!(conn.artist.as_ref(), "");
    assert!(!conn.is_playing);
    assert!(conn.stream_info.is_none());
    assert!(conn.capabilities.can_play_pause);

    let stream = NowPlayingSnapshot::from_usb_audio("streaming", 192_000, 24);
    assert_eq!(stream.title.as_ref(), "USB Audio Active");
    assert_eq!(stream.artist.as_ref(), "");
    assert!(stream.is_playing);
    assert!(stream.capabilities.can_play_pause);
    assert!(stream.capabilities.can_next);
    assert!(stream.capabilities.can_previous);
    let info = stream.stream_info.as_ref().expect("stream metadata");
    assert_eq!(info.codec.as_ref(), "UAC2");
    assert_eq!(info.sample_rate.as_ref(), "192 kHz");
    assert_eq!(info.bit_depth.as_ref(), "24-bit");
    assert_eq!(info.format.as_ref(), "192 kHz • 24-bit • Stereo");
    assert_eq!(info.detail.as_ref(), "USB Audio 2.0 (Async)");

    let (shell, _fb) = make_shell();
    shell.set_source_has_cover_art(&MediaSourceKind::Bluetooth, true);
    shell.apply_audio_sources(&AudioSourcesState {
        active_source: Some(Box::from(screen_manager::ui::SOURCE_ID_USB)),
        pinned_source: None,
        sources: vec![AudioSourceEntry {
            id: Box::from(screen_manager::ui::SOURCE_ID_USB),
            display_name: Box::from("USB Audio"),
            state: Box::from("streaming"),
            sample_rate_hz: 192_000,
            is_active: true,
        }],
    });
    assert_eq!(
        shell.window().get_active_source_id().as_str(),
        screen_manager::ui::SOURCE_ID_USB
    );
    assert!(!shell.window().get_has_cover_art());
    assert_eq!(shell.window().get_stream_codec().as_str(), "UAC2");
    assert_eq!(shell.window().get_stream_sample_rate().as_str(), "192 kHz");
    assert!(shell.window().get_can_play_pause());
    assert!(shell.window().get_can_next());
    assert!(shell.window().get_can_previous());

    // Live transition back to connected clears stream_info immediately.
    shell.apply_audio_sources(&AudioSourcesState {
        active_source: Some(Box::from(screen_manager::ui::SOURCE_ID_USB)),
        pinned_source: None,
        sources: vec![AudioSourceEntry {
            id: Box::from(screen_manager::ui::SOURCE_ID_USB),
            display_name: Box::from("USB Audio"),
            state: Box::from("connected"),
            sample_rate_hz: 0,
            is_active: true,
        }],
    });
    assert_eq!(
        shell.window().get_track_title().as_str(),
        "USB Audio Connected — Ready"
    );
    assert_eq!(shell.window().get_stream_codec().as_str(), "");
}

#[test]
fn usb_audio_hid_keys_and_snapshot_edge_cases() {
    // Verify Consumer Control HID press+release byte sequence.
    let dir = speaker_common::diag::ScopedTempDir::new("usb-hid-test");
    let hid_file = dir.path().join("hidg0");
    std::fs::write(&hid_file, b"").expect("create mock hidg0");
    screen_manager::ui::send_hid_media_key(&hid_file, screen_manager::ui::UsbHidKey::PlayPause)
        .expect("send hid play/pause");
    assert_eq!(
        std::fs::read(&hid_file).expect("read hid"),
        vec![0x01, 0x00]
    );
    screen_manager::ui::send_hid_media_key(&hid_file, screen_manager::ui::UsbHidKey::NextTrack)
        .expect("send hid next");
    assert_eq!(
        std::fs::read(&hid_file).expect("read hid"),
        vec![0x02, 0x00]
    );
    screen_manager::ui::send_hid_media_key(&hid_file, screen_manager::ui::UsbHidKey::PreviousTrack)
        .expect("send hid prev");
    assert_eq!(
        std::fs::read(&hid_file).expect("read hid"),
        vec![0x04, 0x00]
    );
    assert!(
        screen_manager::ui::send_hid_media_key(
            dir.path(),
            screen_manager::ui::UsbHidKey::PlayPause
        )
        .is_err()
    );
    assert_eq!(
        screen_manager::ui::MediaSourceKind::UsbAudio.display_name(),
        "USB Audio"
    );
    assert_eq!(
        screen_manager::ui::MediaSourceKind::UsbAudio.idle_title(),
        "Connect USB-C Audio Source"
    );
    let snap_disc = screen_manager::ui::NowPlayingSnapshot::from_usb_audio("disconnected", 0, 24);
    assert_eq!(snap_disc.title.as_ref(), "Connect USB-C Audio Source");
    let snap_88 = screen_manager::ui::NowPlayingSnapshot::from_usb_audio("streaming", 88_200, 24);
    assert_eq!(
        snap_88.stream_info.as_ref().unwrap().sample_rate.as_ref(),
        "88.2 kHz"
    );
}

struct MockAudioSources1 {
    active: std::sync::Mutex<String>,
}

#[zbus::interface(name = "org.speaker.AudioSources1")]
impl MockAudioSources1 {
    #[zbus(property)]
    fn active_source(&self) -> String {
        self.active.lock().unwrap().clone()
    }

    #[zbus(property)]
    #[expect(clippy::unused_self, reason = "zbus property signature requires &self")]
    fn pinned_source(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    fn sources(&self) -> Vec<(String, String, String, u8, u32, bool)> {
        let active = self.active.lock().unwrap().clone();
        vec![
            (
                "bluetooth".to_owned(),
                "Bluetooth".to_owned(),
                "connected".to_owned(),
                50,
                48_000,
                active == "bluetooth",
            ),
            (
                "rmpd".to_owned(),
                "Radio / MPD".to_owned(),
                "idle".to_owned(),
                30,
                44_100,
                active == "rmpd",
            ),
        ]
    }

    fn select_source(&self, id: &str) {
        id.clone_into(&mut self.active.lock().unwrap());
    }
}

#[tokio::test]
async fn run_sources_session_on_reads_snapshot_and_handles_commands() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;

    let mut daemon = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("dbus-daemon required");
    let mut addr = String::new();
    BufReader::new(daemon.stdout.take().unwrap())
        .read_line(&mut addr)
        .unwrap();
    let addr = addr.trim().to_owned();

    let _server = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .name("org.speaker.AudioManager")
        .unwrap()
        .serve_at(
            "/org/speaker/sources",
            MockAudioSources1 {
                active: Mutex::new("bluetooth".to_owned()),
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap();

    let client = zbus::connection::Builder::address(addr.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();

    let shared = Arc::new(Mutex::new(screen_manager::daemon::BtSharedUpdate::default()));
    let running = Arc::new(AtomicBool::new(true));
    let commands = screen_manager::ui::SourceCommandQueue::default();
    commands.push(screen_manager::ui::SourceCommand::SelectSource(
        "rmpd".into(),
    ));

    let shared_bg = Arc::clone(&shared);
    let running_bg = Arc::clone(&running);
    let commands_bg = commands.clone();
    let task = tokio::spawn(async move {
        let mut backoff = Duration::from_millis(50);
        screen_manager::ui::sources_worker::run_sources_session_on(
            &client,
            &shared_bg,
            &running_bg,
            &commands_bg,
            &mut backoff,
        )
        .await;
    });

    tokio::time::sleep(Duration::from_millis(120)).await;
    running.store(false, Ordering::SeqCst);
    task.await.unwrap();

    let guard = shared.lock().unwrap();
    assert!(guard.audio_sources.is_some());

    let _ = daemon.kill();
    let _ = daemon.wait();
}
