//! Hermetic integration tests for Stage 2/3/4/5 web providers, image guards,
//! resilience/caching, and Bluetooth hi-res upgrade verification.

use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};
use speaker_cover_art::{
    CoverArtConfig, CoverArtResolver, HttpFetch, HttpResponse, ImageKind, LookupOutcome,
    validate_image_bytes,
};

#[expect(
    clippy::cast_sign_loss,
    reason = "synthetic test pixel values are strictly positive in [0.0, 255.0]"
)]
fn encode_jpeg(dim_w: u32, dim_h: u32, quality: u8, variant: bool) -> Vec<u8> {
    let mut img = RgbImage::new(dim_w, dim_h);
    for y in 0..dim_h {
        for x in 0..dim_w {
            let fx = f64::from(x) / f64::from(dim_w);
            let fy = f64::from(y) / f64::from(dim_h);
            let r = if variant {
                ((1.0 - fx) * 200.0 + 30.0) as u8
            } else {
                let diag = ((fx * 3.0).sin() * 0.5 + 0.5) * 200.0 + 30.0;
                let ring = (((fx - 0.5).powi(2) + (fy - 0.5).powi(2)).sqrt() * 14.0).cos() * 60.0;
                (diag + ring).clamp(0.0, 255.0) as u8
            };
            let g = ((1.0 - fy) * 180.0 + 30.0) as u8;
            let b = if variant {
                ((1.0 - fx) * 210.0 + 20.0) as u8
            } else {
                (fx * 210.0 + 20.0) as u8
            };
            img.put_pixel(x, y, Rgb([r, g, b]));
        }
    }
    let mut buf = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut buf, quality);
    enc.encode_image(&img).expect("encode jpeg");
    buf
}

fn json_ok(body: &[u8]) -> HttpFetch {
    HttpFetch::Response(HttpResponse {
        status: 200,
        content_type: Some(Box::from("application/json")),
        retry_after: None,
        final_url: None,
        body: body.to_vec(),
    })
}

fn img_ok(bytes: Vec<u8>) -> HttpFetch {
    HttpFetch::Response(HttpResponse {
        status: 200,
        content_type: Some(Box::from("image/jpeg")),
        retry_after: None,
        final_url: None,
        body: bytes,
    })
}

#[test]
fn image_guard_rejects_svg_tiny_banner_corrupt_and_allows_large_hires() {
    // 1x1 pixel
    let tiny = encode_jpeg(1, 1, 90, false);
    assert!(validate_image_bytes(tiny, ImageKind::TrackArt).is_none());

    // 50x50 (< 64 station min, < 100 track min)
    let small = encode_jpeg(50, 50, 90, false);
    assert!(validate_image_bytes(small.clone(), ImageKind::StationLogo).is_none());
    assert!(validate_image_bytes(small, ImageKind::TrackArt).is_none());

    // 500x100 banner (5:1 aspect ratio)
    let banner = encode_jpeg(500, 100, 90, false);
    assert!(validate_image_bytes(banner, ImageKind::TrackArt).is_none());

    // Corrupt / HTML payload
    assert!(validate_image_bytes(b"<html>404</html>".to_vec(), ImageKind::TrackArt).is_none());

    // High-resolution 1600x1600 image must be accepted without artificial downscaling
    let hires = encode_jpeg(1600, 1600, 85, false);
    let validated = validate_image_bytes(hires, ImageKind::TrackArt).expect("1600x1600 valid");
    assert_eq!((validated.width, validated.height), (1600, 1600));

    // Extreme 10001x10001 outlier must be rejected by MAX_IMAGE_DIMENSION (10k x 10k)
    let mut oversized_png = Vec::new();
    let tiny_img = RgbImage::from_pixel(1, 1, Rgb([0, 0, 0]));
    image::DynamicImage::ImageRgb8(tiny_img)
        .write_to(
            &mut std::io::Cursor::new(&mut oversized_png),
            image::ImageFormat::Png,
        )
        .expect("encode png");
    oversized_png[16..20].copy_from_slice(&10_001_u32.to_be_bytes());
    oversized_png[20..24].copy_from_slice(&10_001_u32.to_be_bytes());
    assert!(validate_image_bytes(oversized_png, ImageKind::TrackArt).is_none());
}

#[tokio::test]
async fn deezer_itunes_musicbrainz_cascade_and_no_429_cache_poisoning() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (resolver, mock) =
        CoverArtResolver::new_mocked_with_disk_cache(CoverArtConfig::default(), dir.path());

    // 1st call: Deezer returns 429, iTunes returns 503, MusicBrainz returns 503 -> TransientError
    mock.push_response(
        "https://api.deezer.com/search",
        HttpFetch::Response(HttpResponse {
            status: 429,
            content_type: None,
            retry_after: None,
            final_url: None,
            body: Vec::new(),
        }),
    );
    mock.push_response(
        "https://itunes.apple.com/search",
        HttpFetch::Response(HttpResponse {
            status: 503,
            content_type: None,
            retry_after: None,
            final_url: None,
            body: Vec::new(),
        }),
    );
    mock.push_response(
        "https://musicbrainz.org/ws/2/recording/",
        HttpFetch::Response(HttpResponse {
            status: 503,
            content_type: None,
            retry_after: None,
            final_url: None,
            body: Vec::new(),
        }),
    );

    let res1 = resolver
        .resolve_track_art(Some("Daft Punk"), Some("Get Lucky"), None, None)
        .await;
    assert_eq!(res1, LookupOutcome::TransientError);

    // 2nd call: NOT poisoned! Deezer succeeds and serves validated 600x600 JPEG
    let art_600 = encode_jpeg(600, 600, 85, false);
    mock.set_response(
        "https://api.deezer.com/search",
        json_ok(
            br#"{"total":1,"data":[{"title":"Get Lucky","artist":{"name":"Daft Punk"},"album":{"title":"Random Access Memories","cover_medium":"https://cdn.dz/med.jpg","cover_xl":"https://cdn.dz/xl.jpg"}}]}"#,
        ),
    );
    mock.set_response("https://cdn.dz/xl.jpg", img_ok(art_600.clone()));

    let res2 = resolver
        .resolve_track_art(Some("Daft Punk"), Some("Get Lucky"), None, None)
        .await;
    assert_eq!(res2, LookupOutcome::Hit(art_600.clone()));

    // 3rd call on fresh resolver sharing the same disk dir hits disk cache!
    let (resolver2, _mock2) =
        CoverArtResolver::new_mocked_with_disk_cache(CoverArtConfig::default(), dir.path());
    let res3 = resolver2
        .resolve_track_art(Some("Daft Punk"), Some("Get Lucky"), None, None)
        .await;
    assert_eq!(res3, LookupOutcome::Hit(art_600));
}

#[tokio::test]
async fn radio_browser_mirror_failover_and_homepage_icon_fallback() {
    let (resolver, mock) = CoverArtResolver::new_mocked(CoverArtConfig::default());
    mock.set_mirrors(vec!["bad.rb.test", "good.rb.test"]);

    // First mirror fails with 503; second mirror returns station with dead favicon + valid homepage
    mock.push_response(
        "https://bad.rb.test/json/stations/search",
        HttpFetch::Response(HttpResponse {
            status: 503,
            content_type: None,
            retry_after: None,
            final_url: None,
            body: Vec::new(),
        }),
    );
    mock.push_response(
        "https://good.rb.test/json/stations/search",
        json_ok(
            br#"[{"name":"FIP","url":"https://stream.fip.fr/fip.mp3","homepage":"https://fip.fr/","favicon":"https://fip.fr/dead.png","lastcheckok":1,"votes":500,"clickcount":1000}]"#,
        ),
    );
    mock.push_response(
        "https://fip.fr/",
        HttpFetch::Response(HttpResponse {
            status: 200,
            content_type: Some(Box::from("text/html")),
            retry_after: None,
            final_url: Some(Box::from("https://fip.fr/")),
            body: br#"<html><head><link rel="apple-touch-icon" sizes="180x180" href="/apple-180.png"></head></html>"#.to_vec(),
        }),
    );
    let logo_180 = encode_jpeg(180, 180, 85, false);
    mock.push_response("https://fip.fr/apple-180.png", img_ok(logo_180.clone()));

    let res = resolver
        .resolve_station_logo("FIP (HLS)", Some("https://stream.fip.fr/fip.mp3"))
        .await;
    assert_eq!(res, LookupOutcome::Hit(logo_180));
}

#[tokio::test]
async fn bluetooth_hires_upgrade_accepts_match_and_rejects_mismatch() {
    let (resolver, mock) = CoverArtResolver::new_mocked(CoverArtConfig::default());
    let bt_200 = encode_jpeg(200, 200, 50, false);
    let preview_100 = encode_jpeg(100, 100, 85, false);
    let hires_600 = encode_jpeg(600, 600, 90, false);

    mock.push_response(
        "https://api.deezer.com/search",
        json_ok(
            br#"{"total":1,"data":[{"title":"Song","artist":{"name":"Artist"},"album":{"title":"Album","cover_medium":"https://dz/p.jpg","cover_xl":"https://dz/xl.jpg"}}]}"#,
        ),
    );
    mock.push_response("https://dz/p.jpg", img_ok(preview_100));
    mock.push_response("https://dz/xl.jpg", img_ok(hires_600.clone()));

    let upgraded = resolver
        .resolve_bluetooth_hires_upgrade(Some("Artist"), Some("Song"), None, &bt_200)
        .await;
    assert_eq!(upgraded, LookupOutcome::Hit(hires_600));

    // Different BT artwork (variant = true) must reject the non-matching web candidate!
    let bt_other = encode_jpeg(200, 200, 50, true);
    let rejected = resolver
        .resolve_bluetooth_hires_upgrade(Some("Artist"), Some("Song"), None, &bt_other)
        .await;
    assert_eq!(rejected, LookupOutcome::NotFound);
}

#[tokio::test]
async fn itunes_and_musicbrainz_cascade_with_lucene_escaping_and_regex_rewrite() {
    let mut cfg = CoverArtConfig {
        provider_deezer: false,
        ..CoverArtConfig::default()
    };
    cfg.match_strictness = speaker_cover_art::MatchStrictness::Relaxed;
    let (resolver, mock) = CoverArtResolver::new_mocked(cfg);

    // iTunes returns legacy `100x100-75.jpg`; 600x600bb 404s, 400x400bb succeeds
    let art_400 = encode_jpeg(400, 400, 85, false);
    mock.set_response(
        "https://itunes.apple.com/search",
        json_ok(
            br#"{"results":[{"artistName":"AC/DC","trackName":"Back In Black","collectionName":"Back In Black","artworkUrl100":"https://mz/100x100-75.jpg"}]}"#,
        ),
    );
    mock.set_response("https://mz/400x400bb.jpg", img_ok(art_400.clone()));

    let res = resolver
        .resolve_track_art(Some("AC/DC"), Some("Back In Black"), None, None)
        .await;
    assert_eq!(res, LookupOutcome::Hit(art_400));

    // Disable iTunes and test MusicBrainz + CAA release-group fallback
    let mut mb_cfg = resolver.config_snapshot();
    mb_cfg.provider_itunes = false;
    resolver.update_config(mb_cfg);

    let art_500 = encode_jpeg(500, 500, 85, false);
    mock.set_response(
        "https://musicbrainz.org/ws/2/recording/",
        json_ok(
            br#"{"recordings":[{"title":"Thunderstruck","artist-credit":[{"name":"AC/DC"}],"releases":[{"id":"rel-1","title":"The Razors Edge","status":"Official","release-group":{"id":"rg-1","primary-type":"Album","secondary-types":[]}}]}]}"#,
        ),
    );
    mock.set_response(
        "https://coverartarchive.org/release-group/rg-1/front-500",
        img_ok(art_500.clone()),
    );

    let mb_res = resolver
        .resolve_track_art(Some("AC/DC"), Some("Thunderstruck"), None, None)
        .await;
    assert_eq!(mb_res, LookupOutcome::Hit(art_500));
}

#[tokio::test]
async fn radio_browser_byurl_head_redirect_and_two_pass_name_search() {
    let (resolver, mock) = CoverArtResolver::new_mocked(CoverArtConfig::default());
    mock.set_mirrors(vec!["rb.test"]);

    // byurl: initial URL returns [], HEAD redirect resolves to https://stream.ex/live
    mock.set_head_redirect("http://stream.ex/old", "https://stream.ex/live");
    let logo_128 = encode_jpeg(128, 128, 85, false);
    mock.push_response("https://rb.test/json/stations/byurl", json_ok(b"[]"));
    mock.push_response(
        "https://rb.test/json/stations/byurl",
        json_ok(
            br#"[{"name":"Example FM","url":"https://stream.ex/live","favicon":"https://ex.fm/logo.jpg","lastcheckok":1,"votes":10,"clickcount":20}]"#,
        ),
    );
    mock.set_response("https://ex.fm/logo.jpg", img_ok(logo_128.clone()));

    let byurl_res = resolver
        .resolve_station_by_url("http://stream.ex/old")
        .await;
    assert!(matches!(byurl_res, LookupOutcome::Hit(ref h) if h.name.as_ref() == "Example FM"));

    // Two-pass name search: Pass 1 (nameExact=true) empty, Pass 2 partial scores & picks domain match
    mock.push_response("https://rb.test/json/stations/search", json_ok(b"[]"));
    mock.push_response(
        "https://rb.test/json/stations/search",
        json_ok(
            br#"[{"name":"Completely Unrelated Radio","url":"https://other.org/s","favicon":"https://other.org/bad.jpg"},{"name":"Jazz FM","url":"https://jazz.ex/live","homepage":"https://jazz.ex/","favicon":"https://jazz.ex/good.jpg","lastcheckok":1}]"#,
        ),
    );
    mock.set_response("https://jazz.ex/good.jpg", img_ok(logo_128.clone()));

    let logo_res = resolver
        .resolve_station_logo("Jazz FM", Some("https://jazz.ex/live"))
        .await;
    assert_eq!(logo_res, LookupOutcome::Hit(logo_128));
}

#[tokio::test]
async fn homepage_icon_manifest_and_og_image_and_sync_apis() {
    let (resolver, mock) = CoverArtResolver::new_mocked(CoverArtConfig::default());
    let manifest_png = encode_jpeg(192, 192, 85, false);
    let og_jpg = encode_jpeg(200, 200, 85, false);

    // 1. Web App Manifest icon
    mock.set_response(
        "https://station1.test/",
        HttpFetch::Response(HttpResponse {
            status: 200,
            content_type: Some(Box::from("text/html")),
            retry_after: None,
            final_url: Some(Box::from("https://station1.test/")),
            body: br#"<html><head><link rel="manifest" href="/site.webmanifest"></head></html>"#
                .to_vec(),
        }),
    );
    mock.set_response(
        "https://station1.test/site.webmanifest",
        json_ok(br#"{"icons":[{"src":"/icon-192.jpg","sizes":"192x192","type":"image/jpeg"}]}"#),
    );
    mock.set_response(
        "https://station1.test/icon-192.jpg",
        img_ok(manifest_png.clone()),
    );
    let got_manifest =
        speaker_cover_art::fetch_homepage_icon(&mock, "https://station1.test/", "ua")
            .expect("manifest icon");
    assert_eq!(got_manifest.bytes, manifest_png);

    // 2. Open Graph og:image fallback
    mock.set_response(
        "https://station2.test/",
        HttpFetch::Response(HttpResponse {
            status: 200,
            content_type: Some(Box::from("text/html")),
            retry_after: None,
            final_url: Some(Box::from("https://station2.test/")),
            body: br#"<html><head><meta property="og:image" content="https://station2.test/og.jpg"></head></html>"#
                .to_vec(),
        }),
    );
    mock.set_response("https://station2.test/og.jpg", img_ok(og_jpg.clone()));
    let got_og = speaker_cover_art::fetch_homepage_icon(&mock, "https://station2.test/", "ua")
        .expect("og image");
    assert_eq!(got_og.bytes, og_jpg);

    // 3. fetch_and_validate_image + sync wrappers + ProviderGuard circuit breaker
    let direct = resolver
        .fetch_and_validate_image("https://station2.test/og.jpg", ImageKind::TrackArt)
        .await;
    assert_eq!(direct, LookupOutcome::Hit(og_jpg));

    let guard =
        speaker_cover_art::ProviderGuard::new(10.0, 2.0, std::time::Duration::from_secs(60), 2);
    assert!(guard.acquire_blocking());
    guard.record_transient_failure(None);
    assert!(!guard.is_circuit_open());
    guard.record_transient_failure(Some(std::time::Duration::from_secs(5)));
    assert!(guard.is_circuit_open());
    assert!(!guard.acquire_blocking());
}

#[test]
fn resilience_lookup_outcome_rate_limit_cooldown_and_singleflight() {
    use speaker_cover_art::{InflightDeduper, LookupOutcome, ProviderGuard};
    use std::time::Duration;

    // LookupOutcome::map, is_hit, is_transient
    let hit = LookupOutcome::Hit(10u32);
    assert!(hit.is_hit());
    assert!(!hit.is_transient());
    assert_eq!(hit.map(|v| v * 2), LookupOutcome::Hit(20));

    let nf: LookupOutcome<u32> = LookupOutcome::NotFound;
    assert!(!nf.is_hit());
    assert!(!nf.is_transient());
    assert_eq!(nf.map(|v| v * 2), LookupOutcome::NotFound);

    let te: LookupOutcome<u32> = LookupOutcome::TransientError;
    assert!(!te.is_hit());
    assert!(te.is_transient());
    assert_eq!(te.map(|v| v * 2), LookupOutcome::TransientError);

    // Circuit breaker trips at failure_threshold and resets after cooldown.
    let guard = ProviderGuard::new(100.0, 1.0, Duration::from_millis(150), 2);
    assert!(guard.acquire_blocking());
    guard.record_transient_failure(None);
    assert!(!guard.is_circuit_open());
    guard.record_transient_failure(None);
    assert!(guard.is_circuit_open());
    assert!(!guard.acquire_blocking());
    std::thread::sleep(Duration::from_millis(175));
    assert!(guard.acquire_blocking());
    assert!(!guard.is_circuit_open());

    // Token-bucket wait <= 2s sleeps and succeeds; > 2s returns false.
    let slow_guard = ProviderGuard::new(0.2, 1.0, Duration::from_secs(1), 2);
    assert!(slow_guard.acquire_blocking());
    assert!(!slow_guard.acquire_blocking());

    // InflightDeduper deduplicates concurrent callers and cleans up on drop.
    let sf: InflightDeduper<String, u32> = InflightDeduper::new();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (rx1, rx2) = tokio::join!(
            sf.run("k".to_owned(), || async {
                tokio::task::yield_now().await;
                42
            }),
            sf.run("k".to_owned(), || async { 99 }),
        );
        assert_eq!(rx1, 42);
        assert_eq!(rx2, 42);
    });
}
