//! Integration tests for `CoverArtSettings` in `CoreConfig` and `BtWebArtTracker`.

use std::time::{Duration, Instant};

use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};
use screen_manager::config::{
    BtUpgradeThresholdPx, BtUpgradeTimeoutMs, CoreConfig, CoverArtSettings, NegativeCacheTtlMins,
};
use screen_manager::daemon::{BtSharedUpdate, BtWebArtTracker};
use speaker_bluetooth::BtPlaybackState;
use speaker_cover_art::{
    CoverArtConfig, CoverArtResolver, HttpFetch, HttpResponse, MatchStrictness,
};

#[expect(
    clippy::cast_sign_loss,
    reason = "synthetic test pixel values are strictly positive in [0.0, 255.0]"
)]
fn encode_test_jpeg(dim: u32, quality: u8) -> Vec<u8> {
    let mut img = RgbImage::new(dim, dim);
    for y in 0..dim {
        for x in 0..dim {
            let fx = f64::from(x) / f64::from(dim);
            let fy = f64::from(y) / f64::from(dim);
            let diag = ((fx * 3.0).sin() * 0.5 + 0.5) * 200.0 + 30.0;
            let ring = (((fx - 0.5).powi(2) + (fy - 0.5).powi(2)).sqrt() * 14.0).cos() * 60.0;
            let r = (diag + ring).clamp(0.0, 255.0) as u8;
            let g = ((1.0 - fy) * 180.0 + 30.0).clamp(0.0, 255.0) as u8;
            let b = (fx * 210.0 + 20.0).clamp(0.0, 255.0) as u8;
            img.put_pixel(x, y, Rgb([r, g, b]));
        }
    }
    let mut buf = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut buf, quality);
    enc.encode_image(&img).expect("encode jpeg");
    buf
}

#[test]
fn core_config_defaults_missing_cover_art_and_validates_bounds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    // Legacy config without `cover_art` key must load cleanly with defaults.
    std::fs::write(&path, r#"{"marquee_fps":60}"#).expect("write legacy config");
    let loaded = CoreConfig::load(&path).expect("load legacy config");
    assert_eq!(loaded.cover_art, CoverArtSettings::default());
    assert_eq!(
        loaded.cover_art.to_cover_art_config(),
        CoverArtConfig::default()
    );

    // Out-of-bounds domain values must be rejected.
    let _ = BtUpgradeThresholdPx::try_from(50).unwrap_err();
    let _ = BtUpgradeThresholdPx::try_from(500).unwrap_err();
    assert_eq!(BtUpgradeThresholdPx::try_from(250).unwrap().value(), 250);

    let _ = BtUpgradeTimeoutMs::try_from(500).unwrap_err();
    let _ = BtUpgradeTimeoutMs::try_from(20_000).unwrap_err();
    assert_eq!(BtUpgradeTimeoutMs::try_from(4_000).unwrap().value(), 4_000);

    let _ = NegativeCacheTtlMins::try_from(1).unwrap_err();
    let _ = NegativeCacheTtlMins::try_from(999).unwrap_err();
    assert_eq!(NegativeCacheTtlMins::try_from(30).unwrap().value(), 30);

    // Round-trip custom strictness & toggles
    let mut custom = CoreConfig::default();
    custom.cover_art.cover_match_strictness = MatchStrictness::Strict;
    custom.cover_art.provider_musicbrainz = false;
    let json = serde_json::to_string(&custom).expect("serialize");
    let roundtrip: CoreConfig = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(
        roundtrip.cover_art.cover_match_strictness,
        MatchStrictness::Strict
    );
    assert!(!roundtrip.cover_art.provider_musicbrainz);
}

#[test]
fn bt_web_art_tracker_upgrades_low_res_bip_and_supports_non_bip_fallback() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bt_path = dir.path().join("bt_200.jpg");
    std::fs::write(&bt_path, encode_test_jpeg(200, 50)).expect("write bt jpeg");

    let (resolver, mock) = CoverArtResolver::new_mocked(CoverArtConfig::default());
    mock.set_response(
        "https://api.deezer.com/search",
        HttpFetch::Response(HttpResponse {
            status: 200,
            content_type: Some(Box::from("application/json")),
            retry_after: None,
            final_url: None,
            body: br#"{"total":1,"data":[{"title":"Song","artist":{"name":"Artist"},"album":{"title":"Album","cover_medium":"https://dz/p.jpg","cover_xl":"https://dz/xl.jpg"}}]}"#.to_vec(),
        }),
    );
    mock.set_response(
        "https://dz/p.jpg",
        HttpFetch::Response(HttpResponse {
            status: 200,
            content_type: Some(Box::from("image/jpeg")),
            retry_after: None,
            final_url: None,
            body: encode_test_jpeg(100, 85),
        }),
    );
    mock.set_response(
        "https://dz/xl.jpg",
        HttpFetch::Response(HttpResponse {
            status: 200,
            content_type: Some(Box::from("image/jpeg")),
            retry_after: None,
            final_url: None,
            body: encode_test_jpeg(600, 90),
        }),
    );

    let mut tracker = BtWebArtTracker::new(resolver);
    let pb = BtPlaybackState {
        title: Box::from("Song"),
        artist: Box::from("Artist"),
        status: Box::from("playing"),
        cover_art_path: Some(Box::from(bt_path.to_string_lossy().as_ref())),
        ..Default::default()
    };

    let mut update = BtSharedUpdate::default();
    tracker.poll_and_schedule(Some(&pb), &mut update);

    let deadline = Instant::now() + Duration::from_secs(5);
    while update.cover.is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
        tracker.poll_and_schedule(Some(&pb), &mut update);
    }
    assert!(
        matches!(update.cover, Some(Some(_))),
        "expected verified hi-res upgrade to publish cover"
    );

    // Non-BIP fallback (no cover_art_path, no image_handle)
    let pb_non_bip = BtPlaybackState {
        title: Box::from("Song"),
        artist: Box::from("Artist"),
        status: Box::from("playing"),
        ..Default::default()
    };
    let mut update2 = BtSharedUpdate::default();
    tracker.poll_and_schedule(Some(&pb_non_bip), &mut update2);
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while update2.cover.is_none() && Instant::now() < deadline2 {
        std::thread::sleep(Duration::from_millis(25));
        tracker.poll_and_schedule(Some(&pb_non_bip), &mut update2);
    }
    assert!(
        matches!(update2.cover, Some(Some(_))),
        "expected non-BIP web fallback to publish cover"
    );

    // Stopping playback on a non-BIP device must clear the web cover art.
    let pb_stopped = BtPlaybackState {
        status: Box::from("stopped"),
        ..Default::default()
    };
    let mut update3 = BtSharedUpdate::default();
    tracker.poll_and_schedule(Some(&pb_stopped), &mut update3);
    assert!(
        matches!(update3.cover, Some(None)),
        "expected stopped non-BIP playback to clear cover art"
    );

    // Combined "Artist - Song" title with empty artist (common on browser AVRCP)
    let pb_combined = BtPlaybackState {
        title: Box::from("Artist - Song"),
        artist: Box::from(""),
        status: Box::from("playing"),
        ..Default::default()
    };
    let mut update4 = BtSharedUpdate::default();
    tracker.poll_and_schedule(Some(&pb_combined), &mut update4);
    let deadline4 = Instant::now() + Duration::from_secs(5);
    while update4.cover.is_none() && Instant::now() < deadline4 {
        std::thread::sleep(Duration::from_millis(25));
        tracker.poll_and_schedule(Some(&pb_combined), &mut update4);
    }
    assert!(
        matches!(update4.cover, Some(Some(_))),
        "expected combined title with empty artist to resolve via web fallback"
    );
}

#[cfg(feature = "ui")]
#[test]
fn cover_art_settings_screen_navigates_and_updates_live_config() {
    use std::sync::{Arc, RwLock};
    use std::time::{Duration, Instant};

    use screen_manager::ui::{AppShell, Framebuffer, MainWindow};
    use slint::Model;
    use speaker_common::diag::ScopedTempDir;

    let fb = Framebuffer::new_mocked().0;
    let _fb_window = fb.init_platform().expect("init mocked platform");
    let window = MainWindow::new().expect("create main window");
    let shell = AppShell::new(window);
    let live_cfg = Arc::new(RwLock::new(CoverArtConfig::default()));
    shell.wire_cover_config(Arc::clone(&live_cfg));
    let dir = ScopedTempDir::new("cover-art-persist");
    let config_path = dir.path().join("settings.json");
    shell.wire_config(&config_path);

    // Settings tab -> Cover Art -> Providers / Advanced sub-screens -> back stack
    shell.window().set_active_tab(5);
    assert!(!shell.window().get_show_cover_art());
    shell.window().set_show_cover_art(true);
    shell.window().set_show_cover_art_providers(true);
    shell.window().invoke_app_bar_back();
    assert!(!shell.window().get_show_cover_art_providers());
    assert!(shell.window().get_show_cover_art());

    shell.window().set_show_cover_art_advanced(true);
    shell.window().invoke_app_bar_back();
    assert!(!shell.window().get_show_cover_art_advanced());
    assert!(shell.window().get_show_cover_art());

    shell.window().invoke_app_bar_back();
    assert!(!shell.window().get_show_cover_art());

    // CoverArtSettings rows are split cleanly into basic (5), providers (4), and advanced (3)
    assert_eq!(shell.window().get_cover_art_settings().row_count(), 5);
    assert_eq!(
        shell.window().get_cover_art_provider_settings().row_count(),
        4
    );
    assert_eq!(
        shell.window().get_cover_art_advanced_settings().row_count(),
        3
    );

    // Toggle and step cover art settings and verify both CoreConfig & live SharedCoverArtConfig update
    shell
        .window()
        .invoke_setting_toggle("mpd_track_art_lookup".into(), false);
    shell
        .window()
        .invoke_setting_toggle("provider_deezer".into(), false);
    shell
        .window()
        .invoke_setting_step("cover_match_strictness".into(), 1);
    shell
        .window()
        .invoke_setting_step("bt_upgrade_threshold_px".into(), 1);
    shell
        .window()
        .invoke_setting_step("bt_upgrade_timeout_ms".into(), -1);
    shell
        .window()
        .invoke_setting_step("negative_cache_ttl_mins".into(), 1);

    let cfg = shell.current_config().cover_art;
    assert!(!cfg.mpd_track_art_lookup);
    assert!(!cfg.provider_deezer);
    assert_eq!(cfg.cover_match_strictness, MatchStrictness::Strict);
    assert_eq!(cfg.bt_upgrade_threshold_px.value(), 275);
    assert_eq!(cfg.bt_upgrade_timeout_ms.value(), 3_500);
    assert_eq!(cfg.negative_cache_ttl_mins.value(), 35);

    let live = live_cfg.read().expect("read live cover config");
    assert!(!live.mpd_track_art_lookup);
    assert!(!live.provider_deezer);
    assert_eq!(live.match_strictness, MatchStrictness::Strict);
    assert_eq!(live.bt_upgrade_threshold_px, 275);
    assert_eq!(live.bt_upgrade_timeout_ms, 3_500);
    assert_eq!(live.negative_cache_ttl_mins, 35);

    // Also trigger a non-cover-art persist (theme change) and verify cover_art
    // settings are persisted to disk and not overwritten by window-only state.
    shell.window().invoke_select_theme(1);
    let deadline = Instant::now() + Duration::from_secs(2);
    let persisted = loop {
        if let Ok(loaded) = CoreConfig::load(&config_path)
            && !loaded.cover_art.provider_deezer
            && loaded.cover_art.bt_upgrade_threshold_px.value() == 275
            && loaded.theme == Some(screen_manager::ui::ThemePreset::from_index(1))
        {
            break loaded;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for cover_art settings to persist to config.json"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(!persisted.cover_art.mpd_track_art_lookup);
    assert_eq!(
        persisted.cover_art.cover_match_strictness,
        MatchStrictness::Strict
    );
    assert_eq!(persisted.cover_art.bt_upgrade_timeout_ms.value(), 3_500);
    assert_eq!(persisted.cover_art.negative_cache_ttl_mins.value(), 35);
}
