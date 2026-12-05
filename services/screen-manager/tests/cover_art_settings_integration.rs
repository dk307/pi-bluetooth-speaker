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
