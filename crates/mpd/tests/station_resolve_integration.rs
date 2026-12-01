//! Integration tests for station identity resolution (name/art waterfall),
//! Radio-Browser by-URL parsing, and the persistent [`StationCache`].

use std::fs;
use std::num::NonZeroUsize;
use std::sync::Arc;

use speaker_common::diag::ScopedTempDir;
use speaker_mpd::{
    ArtSource, StationCache, StationIdentity, StationManifest, StationNameSource,
    StreamArtResolver, StreamArtResult, UNKNOWN_STATION_LABEL, host_display, is_url_like,
    parse_radio_browser_by_url, split_station_label, unescape_regex_literal,
};

#[test]
fn host_display_strips_scheme_path_userinfo_port_and_www() {
    let cases = [
        ("https://stream.zeno.fm/abc", "stream.zeno.fm"),
        ("http://u@h.example:8000/x", "h.example"),
        ("http://[2001:db8::1]:8000/s", "[2001:db8::1]"),
        ("http://[fe80::1%eth0]:8000/s", "[fe80::1]"),
        ("http://user@[fe80::2%wlan0]/live", "[fe80::2]"),
        ("www.example.com", "example.com"),
        ("example.com:8080", "example.com"),
        ("example.com/path?x=1#f", "example.com"),
        ("stream.zeno.fm", "stream.zeno.fm"),
        ("", UNKNOWN_STATION_LABEL),
        ("   ", UNKNOWN_STATION_LABEL),
        ("https://", UNKNOWN_STATION_LABEL),
        ("http://:8000/", UNKNOWN_STATION_LABEL),
        ("HTTPS://UPPER.example/S", "UPPER.example"),
    ];
    for (url, expected) in cases {
        assert_eq!(host_display(url).as_ref(), expected, "url = {url}");
    }
}

#[test]
fn url_like_extinf_titles_are_detected_for_fallback() {
    for url in [
        "http://stream.example/live",
        "HTTPS://Stream.Example/x",
        "icecast://radio.example/live",
        "mms://media.example/stream",
        " https://stream.example/live ",
    ] {
        assert!(is_url_like(url), "url = {url}");
    }
    for label in [
        "SomaFM Groove Salad",
        "Radio Paradise (FLAC)",
        "example.com",
        "https://",
        "://missing-scheme",
        "",
    ] {
        assert!(!is_url_like(label), "label = {label}");
    }
}

#[test]
fn unescape_regex_literal_unescapes_and_trims() {
    let cases = [
        (r"1\.FM\ -\ Blues", "1.FM - Blues"),
        ("plain", "plain"),
        (r"trailing\", "trailing"),
        ("  spaced  ", "spaced"),
        ("", ""),
        (r"lone trailing \", "lone trailing"),
    ];
    for (raw, expected) in cases {
        assert_eq!(
            unescape_regex_literal(raw).as_ref(),
            expected,
            "raw = {raw}"
        );
    }
}

#[test]
fn parse_radio_browser_by_url_fixture_handles_valid_empty_and_invalid() {
    const URL: &str = "https://rp.example/flac";
    // Only a record whose URL matches the queried stream is accepted; a fuzzy
    // `/search` result for an unrelated station must never supply the name.
    let json = br#"[
        {"name": "Wrong Station", "url": "https://other.example/", "favicon": "https://wrong/x.png"},
        {"name": "", "url": "https://rp.example/flac", "favicon": "https://skip/me.png"},
        {"name": "Radio Paradise", "url": "https://rp.example/flac", "favicon": "https://x/y.png"}
    ]"#;
    assert_eq!(
        parse_radio_browser_by_url(json, URL),
        Some((
            "Radio Paradise".to_string(),
            Some("https://x/y.png".to_string())
        ))
    );
    assert_eq!(
        parse_radio_browser_by_url(json, "https://unregistered.example/"),
        None,
        "an unmatched fuzzy result must not supply a station name"
    );

    // `url_resolved` is also authoritative; missing favicon and invalid
    // favicon scheme degrade to `(name, None)`.
    let no_favicon = br#"[{"name": "Solo FM", "url_resolved": "https://rp.example/flac"}]"#;
    assert_eq!(
        parse_radio_browser_by_url(no_favicon, URL),
        Some(("Solo FM".to_string(), None))
    );
    let bad_favicon =
        br#"[{"name": "Solo FM", "url": "https://rp.example/flac", "favicon": "ftp://x"}]"#;
    assert_eq!(
        parse_radio_browser_by_url(bad_favicon, URL),
        Some(("Solo FM".to_string(), None))
    );

    // No non-empty names, invalid JSON, empty array → None.
    assert_eq!(
        parse_radio_browser_by_url(
            br#"[{"name": "  ", "url": "https://rp.example/flac"}]"#,
            URL
        ),
        None
    );
    assert_eq!(parse_radio_browser_by_url(b"not json", URL), None);
    assert_eq!(parse_radio_browser_by_url(b"[]", URL), None);
}

/// Manifest fixture: rule 1 has an escaped `name_match` and a `url_match`;
/// rule 2 is logo-only (matches by URL but carries no `name_match`).
const MANIFEST_TOML: &str = r#"
default_logo = "/logos/default.png"
enable_track_art_lookup = false
enable_station_art_lookup = true

[[station]]
name_match = "1\\.FM\\ -\\ Blues"
url_match = "zeno\\.fm/abc"
logo = "/logos/blues.png"

[[station]]
url_match = "logofix\\.example"
logo = "/logos/fix.png"
"#;

#[tokio::test]
async fn station_identity_manifest_tier_wins_over_byurl_and_hostname() {
    let manifest = StationManifest::from_toml_str(MANIFEST_TOML).expect("valid manifest");
    let (resolver, mock) = StreamArtResolver::new_mocked(manifest);
    // Even with a by-URL mock registered, the offline manifest tier wins.
    mock.set_station_by_url(
        "https://stream.zeno.fm/abc",
        StationIdentity {
            display_name: Box::from("Should Not Win"),
            image_bytes: None,
            name_source: StationNameSource::RadioBrowser,
        },
    );

    let identity = resolver
        .resolve_station_identity("https://stream.zeno.fm/abc")
        .await;
    assert_eq!(identity.display_name.as_ref(), "1.FM - Blues");
    assert_eq!(identity.name_source, StationNameSource::Manifest);
    assert!(identity.image_bytes.is_none());
}

#[tokio::test]
async fn station_identity_byurl_tier_returns_name_and_favicon() {
    let manifest = StationManifest::from_toml_str("").expect("valid manifest");
    let (resolver, mock) = StreamArtResolver::new_mocked(manifest);
    mock.set_station_by_url(
        "https://unknown.example/stream",
        StationIdentity {
            display_name: Box::from("Unknown Stream FM"),
            image_bytes: Some(vec![1, 2, 3]),
            name_source: StationNameSource::RadioBrowser,
        },
    );

    let identity = resolver
        .resolve_station_identity("https://unknown.example/stream")
        .await;
    assert_eq!(identity.display_name.as_ref(), "Unknown Stream FM");
    assert_eq!(identity.name_source, StationNameSource::RadioBrowser);
    assert_eq!(identity.image_bytes, Some(vec![1, 2, 3]));
}

#[tokio::test]
async fn station_identity_hostname_fallback_never_returns_a_url() {
    let manifest = StationManifest::from_toml_str("").expect("valid manifest");
    let (resolver, _mock) = StreamArtResolver::new_mocked(manifest);

    let identity = resolver
        .resolve_station_identity("http://user@stream.zeno.fm:8080/live?x=1")
        .await;
    assert_eq!(identity.display_name.as_ref(), "stream.zeno.fm");
    assert_eq!(identity.name_source, StationNameSource::FallbackHost);
    assert!(identity.image_bytes.is_none());
}

#[tokio::test]
async fn station_identity_skips_byurl_tier_when_station_lookup_disabled() {
    let toml = "enable_station_art_lookup = false\n";
    let manifest = StationManifest::from_toml_str(toml).expect("valid manifest");
    let (resolver, mock) = StreamArtResolver::new_mocked(manifest);
    mock.set_station_by_url(
        "https://disabled.example/s",
        StationIdentity {
            display_name: Box::from("Should Be Skipped"),
            image_bytes: None,
            name_source: StationNameSource::RadioBrowser,
        },
    );

    let identity = resolver
        .resolve_station_identity("https://disabled.example/s")
        .await;
    assert_eq!(identity.display_name.as_ref(), "disabled.example");
    assert_eq!(identity.name_source, StationNameSource::FallbackHost);
}

#[tokio::test]
async fn station_name_for_url_skips_rules_without_name_match() {
    let manifest = StationManifest::from_toml_str(MANIFEST_TOML).expect("valid manifest");
    // Rule 1 matches (has name_match) → its raw pattern.
    assert_eq!(
        manifest.station_name_for_url("https://stream.zeno.fm/abc"),
        Some(r"1\.FM\ -\ Blues")
    );
    // Rule 2 matches by URL but has no name_match → no name from it.
    assert_eq!(
        manifest.station_name_for_url("https://logofix.example/x"),
        None
    );
    // No URL match at all.
    assert_eq!(
        manifest.station_name_for_url("https://other.example/x"),
        None
    );
}

#[tokio::test]
async fn manifest_identity_keeps_its_name_but_uses_the_by_url_favicon() {
    let manifest = StationManifest::from_toml_str(
        r#"
[[station]]
name_match = "Bollywood Hits"
url_match = "stream\\.zeno\\.fm"
logo = "/logos/missing.png"
"#,
    )
    .expect("valid manifest");
    let (resolver, mock) = StreamArtResolver::new_mocked(manifest);
    // The by-URL record has a different name: only its favicon may be used.
    mock.set_station_by_url(
        "https://stream.zeno.fm/abc",
        StationIdentity {
            display_name: "Radio Browser Name".into(),
            image_bytes: Some(vec![4, 5, 6]),
            name_source: StationNameSource::RadioBrowser,
        },
    );

    let identity = resolver
        .resolve_station_identity("https://stream.zeno.fm/abc")
        .await;
    assert_eq!(identity.display_name.as_ref(), "Bollywood Hits");
    assert_eq!(identity.name_source, StationNameSource::Manifest);
    assert_eq!(
        identity.image_bytes.as_deref(),
        Some([4, 5, 6].as_slice()),
        "a manifest name must not discard the by-URL favicon"
    );
}

#[tokio::test]
async fn resolve_art_for_url_prefers_manifest_then_station_lookup_then_default() {
    let manifest = StationManifest::from_toml_str(MANIFEST_TOML).expect("valid manifest");
    let (resolver, mock) = StreamArtResolver::new_mocked(manifest);
    mock.set_local_file("/logos/default.png", vec![9]);
    mock.set_local_file("/logos/fix.png", vec![7]);
    mock.set_station_lookup("Radio X", vec![5]);

    // Tier 1: manifest URL rule beats everything.
    let res = resolver
        .resolve_art_for_url("https://logofix.example/x", Some("Radio X"))
        .await;
    assert_eq!(res.image_bytes, Some(vec![7]));
    assert_eq!(res.source, ArtSource::StationManifest);

    // Tier 2: Radio-Browser logo by resolved name.
    let res = resolver
        .resolve_art_for_url("https://no-rule.example/s", Some("Radio X"))
        .await;
    assert_eq!(res.image_bytes, Some(vec![5]));
    assert_eq!(res.source, ArtSource::RadioBrowser);

    // Tier 3: configured default logo.
    let res = resolver
        .resolve_art_for_url("https://no-rule.example/s", None)
        .await;
    assert_eq!(res.image_bytes, Some(vec![9]));
    assert_eq!(res.source, ArtSource::DefaultLogo);
}

#[tokio::test]
async fn resolve_art_for_url_returns_empty_result_when_nothing_matches() {
    let manifest = StationManifest::from_toml_str("").expect("valid manifest");
    let (resolver, _mock) = StreamArtResolver::new_mocked(manifest);

    let res = resolver
        .resolve_art_for_url("https://nothing.example/s", Some("Nobody"))
        .await;
    assert_eq!(res, StreamArtResult::default());
}

fn sample_identity(name: &str, source: StationNameSource) -> StationIdentity {
    StationIdentity {
        display_name: Box::from(name),
        image_bytes: None,
        name_source: source,
    }
}

#[test]
fn station_cache_roundtrips_name_and_art_bytes() {
    let tmp = ScopedTempDir::new("roundtrip");
    let cache = StationCache::at(tmp.path()).expect("cache dir must open");

    let identity = StationIdentity {
        display_name: Box::from("Radio Paradise"),
        image_bytes: Some(vec![10, 20, 30]),
        name_source: StationNameSource::RadioBrowser,
    };
    cache
        .put("https://rp.example/stream", identity)
        .expect("put must succeed");

    let loaded = cache
        .get("https://rp.example/stream")
        .expect("cached entry must be found");
    assert_eq!(loaded.display_name.as_ref(), "Radio Paradise");
    assert_eq!(loaded.image_bytes, Some(vec![10, 20, 30]));
    assert_eq!(loaded.name_source, StationNameSource::RadioBrowser);

    // Unknown URL → miss.
    assert!(cache.get("https://other.example/s").is_none());

    // Atomic index: no temp file left behind, and a fresh open sees the entry.
    assert!(!tmp.path().join("index.json.tmp").exists());
    let reopened = StationCache::at(tmp.path()).expect("reopen must succeed");
    let loaded = reopened
        .get("https://rp.example/stream")
        .expect("entry must survive reopen");
    assert_eq!(loaded.display_name.as_ref(), "Radio Paradise");
}

#[test]
fn station_cache_get_name_never_reads_the_art_blob() {
    let tmp = ScopedTempDir::new("name-only");
    let cache = StationCache::at(tmp.path()).expect("cache dir must open");
    let url = "https://name-only.example/stream";
    cache
        .put(
            url,
            StationIdentity {
                display_name: Box::from("Name Only Radio"),
                image_bytes: Some(vec![9, 9, 9]),
                name_source: StationNameSource::RadioBrowser,
            },
        )
        .expect("put must succeed");

    // Simulate an unreadable/removed blob: the name stays available without
    // touching disk, while `get` degrades to `image_bytes: None`.
    for entry in fs::read_dir(tmp.path()).expect("read cache dir") {
        let path = entry.expect("dir entry").path();
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("art-"))
        {
            fs::remove_file(path).expect("remove art blob");
        }
    }

    assert_eq!(
        cache.get_name(url).as_deref(),
        Some("Name Only Radio"),
        "row builders need only the cached label"
    );
    let full = cache.get(url).expect("index entry still readable");
    assert_eq!(full.display_name.as_ref(), "Name Only Radio");
    assert_eq!(full.image_bytes, None);
}

#[tokio::test]
async fn station_cache_async_wrappers_roundtrip_art_and_names() {
    let tmp = ScopedTempDir::new("async-cache");
    let cache = Arc::new(StationCache::at(tmp.path()).expect("cache dir must open"));
    let url: Box<str> = "https://async.example/stream".into();
    let identity = StationIdentity {
        display_name: Box::from("Async Radio"),
        image_bytes: Some(vec![1, 2, 3, 4]),
        name_source: StationNameSource::RadioBrowser,
    };

    Arc::clone(&cache)
        .put_async(url.clone(), identity.clone())
        .await
        .expect("async put must succeed");
    let loaded = Arc::clone(&cache)
        .get_async(url.clone())
        .await
        .expect("async get must find the entry");
    assert_eq!(loaded.display_name, identity.display_name);
    assert_eq!(loaded.image_bytes, identity.image_bytes);
    assert_eq!(loaded.name_source, identity.name_source);

    // Replacing art with an undecodable payload is still persisted faithfully;
    // the worker now validates decode before calling `put_async`.
    let mut refreshed = loaded;
    refreshed.image_bytes = Some(vec![5, 6]);
    Arc::clone(&cache)
        .put_async(url.clone(), refreshed)
        .await
        .expect("async refresh must succeed");
    let name = cache.get_name(&url).expect("name-only lookup");
    assert_eq!(name.as_ref(), "Async Radio");
    assert_eq!(
        Arc::clone(&cache).get_async(url).await.unwrap().image_bytes,
        Some(vec![5, 6])
    );
}

#[test]
fn station_cache_keeps_prior_art_when_new_put_has_no_bytes() {
    let tmp = ScopedTempDir::new("keep-art");
    let cache = StationCache::at(tmp.path()).expect("cache dir must open");

    let with_art = StationIdentity {
        display_name: Box::from("Old Name"),
        image_bytes: Some(vec![1, 1, 1]),
        name_source: StationNameSource::Manifest,
    };
    cache.put("u", with_art).expect("put must succeed");

    // New resolution without art (transient failure) keeps name fresh but
    // must not erase the working blob (failure keeps prior art).
    let no_art = sample_identity("New Name", StationNameSource::FallbackHost);
    cache.put("u", no_art).expect("put must succeed");

    let loaded = cache.get("u").expect("entry must exist");
    assert_eq!(loaded.display_name.as_ref(), "New Name");
    assert_eq!(loaded.image_bytes, Some(vec![1, 1, 1]));

    // Empty-bytes arm behaves the same.
    let empty_art = StationIdentity {
        display_name: Box::from("Third Name"),
        image_bytes: Some(Vec::new()),
        name_source: StationNameSource::FallbackHost,
    };
    cache.put("u", empty_art).expect("put must succeed");
    let loaded = cache.get("u").expect("entry must exist");
    assert_eq!(loaded.display_name.as_ref(), "Third Name");
    assert_eq!(loaded.image_bytes, Some(vec![1, 1, 1]));
}

#[test]
fn station_cache_oversized_art_falls_back_to_name_only() {
    let tmp = ScopedTempDir::new("oversized");
    let cache = StationCache::at(tmp.path()).expect("cache dir must open");

    let oversized = StationIdentity {
        display_name: Box::from("Big Logo"),
        image_bytes: Some(vec![0; 4 * 1024 * 1024 + 1]),
        name_source: StationNameSource::RadioBrowser,
    };
    cache.put("u", oversized).expect("put must succeed");

    let loaded = cache.get("u").expect("entry must exist");
    assert_eq!(loaded.display_name.as_ref(), "Big Logo");
    assert!(loaded.image_bytes.is_none());
    // No blob file was written for the rejected bytes.
    let blobs = fs::read_dir(tmp.path())
        .expect("dir readable")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("art-"))
        .count();
    assert_eq!(blobs, 0);
}

#[test]
fn station_cache_corrupt_index_recovers_to_empty() {
    let tmp = ScopedTempDir::new("corrupt");
    fs::write(tmp.path().join("index.json"), b"{ not json").expect("write garbage");

    let cache = StationCache::at(tmp.path()).expect("corrupt index must not fail open");
    assert!(cache.get("anything").is_none());

    // The recovered cache is fully usable.
    cache
        .put(
            "u",
            sample_identity("Recovered", StationNameSource::Manifest),
        )
        .expect("put must succeed");
    let loaded = cache.get("u").expect("entry must exist");
    assert_eq!(loaded.display_name.as_ref(), "Recovered");
}

#[test]
fn station_cache_fifo_eviction_drops_oldest_record_and_blob() {
    let tmp = ScopedTempDir::new("evict");
    let cache = StationCache::at_with_capacity(tmp.path(), NonZeroUsize::new(2).unwrap())
        .expect("cache dir must open");

    for (url, name) in [("u1", "One"), ("u2", "Two"), ("u3", "Three")] {
        let identity = StationIdentity {
            display_name: Box::from(name),
            image_bytes: Some(vec![url.len() as u8]),
            name_source: StationNameSource::Manifest,
        };
        cache.put(url, identity).expect("put must succeed");
    }

    assert!(cache.get("u1").is_none(), "oldest entry evicted");
    assert!(cache.get("u2").is_some());
    assert!(cache.get("u3").is_some());

    // Only the two surviving blobs remain on disk.
    let blobs: Vec<String> = fs::read_dir(tmp.path())
        .expect("dir readable")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("art-"))
        .collect();
    assert_eq!(blobs.len(), 2, "evicted blob deleted: {blobs:?}");

    // A fresh open honors the persisted (evicted) state.
    let reopened = StationCache::at(tmp.path()).expect("reopen must succeed");
    assert!(reopened.get("u1").is_none());
    assert!(reopened.get("u3").is_some());
}

#[test]
fn split_station_label_moves_technical_info_out_of_the_name() {
    let cases = [
        (
            "Radio Paradise Main Mix (FLAC)",
            "Radio Paradise Main Mix",
            Some("FLAC"),
        ),
        (
            "SomaFM Groove Salad (ICY MP3)",
            "SomaFM Groove Salad",
            Some("ICY - MP3"),
        ),
        (
            "Radio Paradise Main Mix (AAC 320k)",
            "Radio Paradise Main Mix",
            Some("AAC - 320k"),
        ),
        ("Hits Of Bollywood", "Hits Of Bollywood", None),
        ("BBC (Live)", "BBC", None),
        ("  FIP  ", "FIP", None),
        ("Name (", "Name (", None),
    ];
    for (label, name, info) in cases {
        let (got_name, got_info) = split_station_label(label);
        assert_eq!(&*got_name, name, "label {label}");
        assert_eq!(got_info.as_deref(), info, "label {label}");
    }
}

#[test]
fn a_failed_index_write_keeps_the_previous_art_for_a_refreshed_url() {
    let dir = ScopedTempDir::new("overwrite-rollback");
    let cache = StationCache::at_with_capacity(dir.path(), NonZeroUsize::new(4).expect("4"))
        .expect("cache");
    let url = "http://example.invalid/station";
    let identity = |bytes: Vec<u8>| StationIdentity {
        display_name: "Station".into(),
        image_bytes: Some(bytes),
        name_source: StationNameSource::RadioBrowser,
    };

    cache.put(url, identity(vec![1, 2, 3])).expect("first put");
    // Block the atomic index rename for the refresh.
    fs::create_dir(dir.path().join("index.json.tmp")).expect("blocked temp path");
    assert!(
        cache.put(url, identity(vec![9, 8, 7])).is_err(),
        "the refresh's index write must fail"
    );

    let cached = cache.get(url).expect("the old index entry stays in memory");
    assert_eq!(
        cached.image_bytes.as_deref(),
        Some([1, 2, 3].as_slice()),
        "a failed index write must not replace the committed art"
    );
    let blobs = fs::read_dir(dir.path())
        .expect("read dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("art-"))
        .filter_map(|e| fs::read(e.path()).ok())
        .collect::<Vec<_>>();
    assert!(
        blobs.iter().any(|bytes| bytes.as_slice() == [1, 2, 3]),
        "the committed blob must survive on disk"
    );
    assert!(
        blobs.iter().any(|bytes| bytes.as_slice() == [9, 8, 7]),
        "the freshly written blob is harmless orphaned garbage until the index commits"
    );
}

#[test]
fn a_failed_index_write_never_deletes_evicted_art_blobs() {
    let dir = ScopedTempDir::new("eviction-rollback");
    let cache = StationCache::at_with_capacity(dir.path(), NonZeroUsize::new(1).expect("1"))
        .expect("cache");
    let art = |name: &str| StationIdentity {
        display_name: name.into(),
        image_bytes: Some(vec![1, 2, 3]),
        name_source: StationNameSource::RadioBrowser,
    };

    cache
        .put("http://example.invalid/first", art("First"))
        .expect("first put");
    // Make the atomic index write fail: `fs::write` cannot replace a directory.
    fs::create_dir(dir.path().join("index.json.tmp")).expect("blocked temp path");

    assert!(
        cache
            .put("http://example.invalid/second", art("Second"))
            .is_err(),
        "the index write must surface its I/O error"
    );
    let blobs = fs::read_dir(dir.path())
        .expect("read dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("art-"))
        .count();
    assert_eq!(
        blobs, 2,
        "the old blob must survive until the new index is durable"
    );
    let cached = cache
        .get("http://example.invalid/first")
        .expect("old entry still indexed in memory");
    assert!(cached.image_bytes.is_some(), "old art still readable");
}

#[test]
fn in_memory_cache_keeps_names_without_persisting_art() {
    let cache = StationCache::in_memory(NonZeroUsize::new(2).expect("2 != 0"));
    let url = "http://example.invalid/stream";
    cache
        .put(
            url,
            StationIdentity {
                display_name: "Example Radio".into(),
                image_bytes: Some(vec![1, 2, 3]),
                name_source: StationNameSource::RadioBrowser,
            },
        )
        .expect("in-memory put never touches disk");
    let cached = cache.get(url).expect("name cached in memory");
    assert_eq!(&*cached.display_name, "Example Radio");
    assert!(
        cached.image_bytes.is_none(),
        "art is resolved fresh in the disk-free fallback"
    );

    for i in 0..3 {
        cache
            .put(
                &format!("http://example.invalid/{i}"),
                sample_identity(
                    &format!("http://example.invalid/{i}"),
                    StationNameSource::FallbackHost,
                ),
            )
            .expect("put");
    }
    assert!(cache.get(url).is_none(), "oldest entry evicted at capacity");
}

#[test]
fn station_cache_creates_nested_directories_and_defaults_capacity() {
    let tmp = ScopedTempDir::new("nested");
    let nested = tmp.path().join("a/b/c");
    let cache = StationCache::at(&nested).expect("nested dir must be created");
    assert!(nested.is_dir());

    // Default-capacity constructor stores >2 entries without evicting.
    for i in 0..50 {
        let url = format!("u{i}");
        cache
            .put(&url, sample_identity(&url, StationNameSource::FallbackHost))
            .expect("put must succeed");
    }
    for i in 0..50 {
        assert!(cache.get(&format!("u{i}")).is_some());
    }
}
