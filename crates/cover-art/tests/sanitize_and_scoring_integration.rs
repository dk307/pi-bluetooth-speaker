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

fn scoring_candidate(
    artist: &str,
    title: &str,
    album: Option<&str>,
    release_type: CandidateReleaseType,
    tag: &str,
) -> TrackCandidate {
    TrackCandidate {
        provider: TrackProvider::Deezer,
        artist: Box::from(artist),
        title: Box::from(title),
        album: album.map(Box::from),
        release_type,
        preview_url: Box::from("https://ex/p.jpg"),
        hires_url: Box::from(format!("https://ex/{tag}.jpg")),
        fallback_urls: vec![],
    }
}

#[test]
fn scoring_skips_empty_and_unrelated_candidates() {
    let query = sanitize_track_query(Some("The Beatles"), Some("Hey Jude"), None, None)
        .expect("valid query");
    let candidates = vec![
        scoring_candidate(
            "   ",
            "Hey Jude",
            None,
            CandidateReleaseType::Album,
            "empty-artist",
        ),
        scoring_candidate(
            "The Beatles",
            "",
            None,
            CandidateReleaseType::Album,
            "empty-title",
        ),
        scoring_candidate(
            "Zzqqx Wkj",
            "Plmokn Iuhg",
            None,
            CandidateReleaseType::Album,
            "unrelated",
        ),
        scoring_candidate(
            "The Beatles",
            "Hey Jude",
            None,
            CandidateReleaseType::Album,
            "exact",
        ),
    ];
    let scored = score_candidates(&query, candidates, MatchStrictness::Balanced);
    assert_eq!(scored.len(), 1);
    assert_eq!(
        scored[0].candidate.hires_url.as_ref(),
        "https://ex/exact.jpg"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one candidate table asserting every album/release tier in score order"
)]
fn scoring_album_bonuses_release_tiers_and_stable_ties() {
    let query = sanitize_track_query(
        Some("The Beatles"),
        Some("Hey Jude"),
        Some("Abbey Road"),
        None,
    )
    .expect("valid query with album");
    // Exact artist+title gives 35 + 45 + 10 + 10 = 100 before album/release adjustments.
    let candidates = vec![
        scoring_candidate(
            "The Beatles",
            "Hey Jude",
            None,
            CandidateReleaseType::Album,
            "none",
        ),
        scoring_candidate(
            "The Beatles",
            "Hey Jude",
            Some("Abbey Road"),
            CandidateReleaseType::Album,
            "album-exact",
        ),
        scoring_candidate(
            "The Beatles",
            "Hey Jude",
            Some("The Abbey Road"),
            CandidateReleaseType::Album,
            "album-near",
        ),
        scoring_candidate(
            "The Beatles",
            "Hey Jude",
            Some("Zzz Qqq Xxx"),
            CandidateReleaseType::Album,
            "album-unrelated",
        ),
        scoring_candidate(
            "The Beatles",
            "Hey Jude",
            Some("!!!"),
            CandidateReleaseType::Album,
            "album-empty",
        ),
        scoring_candidate(
            "The Beatles",
            "Hey Jude",
            None,
            CandidateReleaseType::Single,
            "single",
        ),
        scoring_candidate(
            "The Beatles",
            "Hey Jude",
            None,
            CandidateReleaseType::Ep,
            "ep",
        ),
        scoring_candidate(
            "The Beatles",
            "Hey Jude",
            None,
            CandidateReleaseType::Unknown,
            "unknown",
        ),
        scoring_candidate(
            "The Beatles",
            "Hey Jude",
            None,
            CandidateReleaseType::Compilation,
            "compilation",
        ),
    ];
    let scored = score_candidates(&query, candidates, MatchStrictness::Balanced);
    let tags: Vec<&str> = scored
        .iter()
        .map(|s| {
            s.candidate
                .hires_url
                .strip_prefix("https://ex/")
                .expect("tag prefix")
                .strip_suffix(".jpg")
                .expect("tag suffix")
        })
        .collect();
    // Descending score; the three 108-point ties keep input order; the
    // Compilation candidate (100 - 80 = 20) falls below the 45-point floor.
    assert_eq!(
        tags,
        [
            "album-exact",
            "album-near",
            "single",
            "none",
            "album-unrelated",
            "album-empty",
            "ep",
            "unknown",
        ]
    );
    let score_of = |tag: &str| {
        scored
            .iter()
            .find(|s| s.candidate.hires_url.as_ref() == format!("https://ex/{tag}.jpg"))
            .expect("candidate present")
            .score
    };
    assert!((score_of("none") - 108.0).abs() < 1e-9);
    assert!((score_of("album-exact") - 120.0).abs() < 1e-9);
    assert!((score_of("album-near") - 113.0).abs() < 1e-9);
    assert!((score_of("album-unrelated") - 108.0).abs() < 1e-9);
    assert!((score_of("album-empty") - 108.0).abs() < 1e-9);
    assert!((score_of("single") - 110.0).abs() < 1e-9);
    assert!((score_of("ep") - 104.0).abs() < 1e-9);
    assert!((score_of("unknown") - 100.0).abs() < 1e-9);
}

#[test]
fn scoring_swapped_sum_wins_and_exact_bonus_paths() {
    // Both orientations clear the floors (cross-similarity ~0.94); the
    // swapped orientation sums higher (1.0 + 1.0) and must win.
    let query = sanitize_track_query(
        Some("Hello World Africa"),
        Some("Hello Africa World"),
        None,
        None,
    )
    .expect("valid query");
    let candidates = vec![scoring_candidate(
        "Hello Africa World",
        "Hello World Africa",
        None,
        CandidateReleaseType::Album,
        "swapped",
    )];
    let scored = score_candidates(&query, candidates, MatchStrictness::Balanced);
    assert_eq!(scored.len(), 1);
    assert!(scored[0].matched_swapped);
    assert!((scored[0].score - 108.0).abs() < 1e-9);

    let query = sanitize_track_query(Some("The Beatles"), Some("Hey Jude"), None, None)
        .expect("valid query");
    // Artist exact (bonus), title near-miss (~0.95, no bonus).
    let candidates = vec![scoring_candidate(
        "The Beatles",
        "Hey Judd",
        None,
        CandidateReleaseType::Album,
        "artist-exact",
    )];
    let scored = score_candidates(&query, candidates, MatchStrictness::Balanced);
    assert_eq!(scored.len(), 1);
    assert!(!scored[0].matched_swapped);
    assert!((95.0..=96.5).contains(&scored[0].score));

    // Title exact (bonus), artist near-miss (~0.98, no bonus).
    let candidates = vec![scoring_candidate(
        "The Beatle",
        "Hey Jude",
        None,
        CandidateReleaseType::Album,
        "title-exact",
    )];
    let scored = score_candidates(&query, candidates, MatchStrictness::Balanced);
    assert_eq!(scored.len(), 1);
    assert!(!scored[0].matched_swapped);
    assert!((96.5..=98.5).contains(&scored[0].score));
}
