//! Integration tests for Stage 1 sanitization and Stage 2 candidate scoring.

use speaker_cover_art::{
    CandidateReleaseType, MatchStrictness, TrackCandidate, TrackProvider,
    normalize_cache_component, normalize_for_match, sanitize_track_query, score_candidates,
};

#[test]
fn rejects_jingles_ads_placeholders_and_station_names() {
    let bad_cases = [
        (
            None,
            Some("Radio Paradise - Jingle 01"),
            Some("Radio Paradise"),
        ),
        (Some("Station ID"), Some("Top of the Hour"), None),
        (Some("Promo"), Some("Weekend Mix"), None),
        (Some("Commercial"), Some("Buy Now"), None),
        (Some("Unknown Artist"), Some("Track One"), None),
        (Some("Various Artists"), Some("Song"), None),
        (Some("N/A"), Some("Title"), None),
        (Some("A"), Some("Title"), None),
        (Some("FIP"), Some("La Nuit"), Some("FIP")),
        (None, Some("Just A Single String Without Dash"), None),
    ];

    for (artist, title, station) in bad_cases {
        assert!(
            sanitize_track_query(artist, title, None, station).is_none(),
            "expected None for artist={artist:?}, title={title:?}, station={station:?}"
        );
    }
}

#[test]
fn parses_delimiters_strips_noise_and_preserves_requested_variants() {
    let q1 = sanitize_track_query(None, Some(r#""Bohemian Rhapsody" by Queen"#), None, None)
        .expect("quoted by");
    assert_eq!(q1.artist.as_ref(), "Queen");
    assert_eq!(q1.title.as_ref(), "Bohemian Rhapsody");

    let q2 = sanitize_track_query(
        None,
        Some("01. Daft Punk – Get Lucky (feat. Pharrell Williams) [Official Video] (2013 Remastered)"),
        None,
        None,
    )
    .expect("en-dash + noise");
    assert_eq!(q2.artist.as_ref(), "Daft Punk");
    assert_eq!(q2.title.as_ref(), "Get Lucky");

    let q3 = sanitize_track_query(
        None,
        Some("Steve Weingart & Renee Jones - Twenty Twelve - Observatory"),
        None,
        None,
    )
    .expect("3-dash album hint");
    assert_eq!(q3.artist.as_ref(), "Steve Weingart & Renee Jones");
    assert_eq!(q3.title.as_ref(), "Twenty Twelve");
    assert_eq!(q3.album.as_deref(), Some("Observatory"));

    let q4 = sanitize_track_query(
        None,
        Some("Pink Floyd - Comfortably Numb - Remastered 2011"),
        None,
        None,
    )
    .expect("3-dash version tag");
    assert_eq!(q4.album, None);

    let q5 = sanitize_track_query(Some("Nirvana"), Some("About a Girl (Live)"), None, None)
        .expect("explicit live");
    assert!(q5.variants.live);
}

#[test]
fn unicode_normalization_folds_diacritics_and_case() {
    assert_eq!(normalize_for_match("Édith Piaf"), "edith piaf");
    assert_eq!(normalize_for_match("Motörhead"), "motorhead");
    assert_eq!(normalize_for_match("Кино"), "kino");
    assert_eq!(normalize_for_match("Mumford & Sons"), "mumford and sons");

    let k1 = normalize_cache_component("E\u{0301}dith Piaf"); // NFD
    let k2 = normalize_cache_component("édith piaf"); // NFC lowercase
    assert_eq!(k1, k2);
}

#[test]
fn scoring_rejects_karaoke_and_compilations_and_handles_swapped_order() {
    let query = sanitize_track_query(Some("The Beatles"), Some("Hey Jude"), None, None)
        .expect("valid query");

    let candidates = vec![
        TrackCandidate {
            provider: TrackProvider::Itunes,
            artist: Box::from("Charttraxx Karaoke"),
            title: Box::from("Hey Jude (Karaoke Version)"),
            album: Some(Box::from("Karaoke Hits")),
            release_type: CandidateReleaseType::Album,
            preview_url: Box::from("https://ex/p1.jpg"),
            hires_url: Box::from("https://ex/h1.jpg"),
            fallback_urls: vec![],
        },
        TrackCandidate {
            provider: TrackProvider::Itunes,
            artist: Box::from("The Beatles"),
            title: Box::from("Hey Jude"),
            album: Some(Box::from("Greatest Hits Compilation")),
            release_type: CandidateReleaseType::Compilation,
            preview_url: Box::from("https://ex/p2.jpg"),
            hires_url: Box::from("https://ex/h2.jpg"),
            fallback_urls: vec![],
        },
        TrackCandidate {
            provider: TrackProvider::Deezer,
            artist: Box::from("The Beatles"),
            title: Box::from("Hey Jude"),
            album: Some(Box::from("Hey Jude - Single")),
            release_type: CandidateReleaseType::Single,
            preview_url: Box::from("https://ex/p3.jpg"),
            hires_url: Box::from("https://ex/h3.jpg"),
            fallback_urls: vec![],
        },
    ];

    let scored = score_candidates(&query, candidates, MatchStrictness::Balanced);
    assert_eq!(scored.len(), 1);
    assert_eq!(scored[0].candidate.hires_url.as_ref(), "https://ex/h3.jpg");
    assert!(!scored[0].matched_swapped);

    // Reversed Title - Artist query (common on Polish/European radio streams)
    let reversed = sanitize_track_query(None, Some("Africa - Toto"), None, None).expect("reversed");
    let cand = vec![TrackCandidate {
        provider: TrackProvider::Deezer,
        artist: Box::from("Toto"),
        title: Box::from("Africa"),
        album: Some(Box::from("Toto IV")),
        release_type: CandidateReleaseType::Album,
        preview_url: Box::from("https://ex/p.jpg"),
        hires_url: Box::from("https://ex/h.jpg"),
        fallback_urls: vec![],
    }];
    let swapped_scored = score_candidates(&reversed, cand, MatchStrictness::Balanced);
    assert_eq!(swapped_scored.len(), 1);
    assert!(swapped_scored[0].matched_swapped);
}

#[test]
fn strips_redundant_artist_prefix_from_title_and_lyrics_tag() {
    let q1 = sanitize_track_query(
        Some("Alex Warren"),
        Some("Alex Warren - Ordinary (Official Video)"),
        None,
        None,
    )
    .expect("redundant artist prefix query");
    assert_eq!(q1.artist.as_ref(), "Alex Warren");
    assert_eq!(q1.title.as_ref(), "Ordinary");

    let q2 = sanitize_track_query(
        Some("Zach Bryan"),
        Some("Zach Bryan - Lies (feat. Lana Del Rey) (Official Audio)"),
        None,
        None,
    )
    .expect("redundant artist prefix with feat");
    assert_eq!(q2.artist.as_ref(), "Zach Bryan");
    assert_eq!(q2.title.as_ref(), "Lies");

    let q3 = sanitize_track_query(
        Some("Teddy Swims"),
        Some("Lose Control (Lyrics)"),
        None,
        None,
    )
    .expect("lyrics tag stripped");
    assert_eq!(q3.artist.as_ref(), "Teddy Swims");
    assert_eq!(q3.title.as_ref(), "Lose Control");
}
