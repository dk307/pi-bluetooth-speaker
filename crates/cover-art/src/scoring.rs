//! Stage 2: Local candidate scoring and confidence floor gate.
//!
//! Evaluates `limit=10` candidates in both normal `(artist, title)` and
//! swapped `(title, artist)` orientations, applies steep asymmetric penalties
//! for karaoke/tribute/compilation/unsolicited variant decoys, and rejects
//! any candidate below the configured acceptance floor.

use std::cmp::Ordering;

use strsim::jaro_winkler;

use crate::config::MatchStrictness;
use crate::sanitize::{SanitizedTrackQuery, normalize_for_match, strip_search_noise};

/// Upstream track metadata provider that supplied a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackProvider {
    /// Deezer Public Search API.
    Deezer,
    /// Apple iTunes Search API.
    Itunes,
    /// `MusicBrainz` WS/2 + Cover Art Archive.
    MusicBrainz,
}

/// Release classification reported by or inferred from a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CandidateReleaseType {
    /// Studio single release.
    Single,
    /// Studio album release.
    Album,
    /// Extended play release.
    Ep,
    /// Compilation / greatest-hits / DJ-mix release.
    Compilation,
    /// Unspecified release type.
    #[default]
    Unknown,
}

/// Raw track artwork candidate returned by a Stage 2 provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackCandidate {
    /// Provider that produced this candidate.
    pub provider: TrackProvider,
    /// Candidate artist name.
    pub artist: Box<str>,
    /// Candidate track title.
    pub title: Box<str>,
    /// Candidate album/release title, if available.
    pub album: Option<Box<str>>,
    /// Release classification.
    pub release_type: CandidateReleaseType,
    /// Small preview thumbnail URL for fast Bluetooth visual verification.
    pub preview_url: Box<str>,
    /// Preferred high-resolution cover art URL.
    pub hires_url: Box<str>,
    /// Ordered fallback image URLs if `hires_url` fails or is missing.
    pub fallback_urls: Vec<Box<str>>,
}

/// Candidate that passed both similarity floors and the total score gate.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredCandidate {
    /// Underlying track candidate.
    pub candidate: TrackCandidate,
    /// Composite score after similarity, release-type, and penalty adjustments.
    pub score: f64,
    /// `true` if matched via swapped `(title, artist)` orientation.
    pub matched_swapped: bool,
}

const HARD_BAD_TOKENS: &[&str] = &[
    "karaoke",
    "tribute",
    "in the style of",
    "made famous by",
    "cover band",
    "lullaby",
    "8 bit",
    "8-bit",
    "ringtone",
];

const COMPILATION_TOKENS: &[&str] = &[
    "greatest hits",
    "best of",
    "now that s what i call",
    "now thats what i call",
    "compilation",
    "dj mix",
    "dj-mix",
    "anthology",
];

/// Scores and filters `candidates` against `query` using `strictness`.
///
/// Returned candidates are sorted by descending score and guaranteed to clear
/// both the two-sided similarity floor and `strictness.min_accept_score()`.
#[must_use]
pub fn score_candidates(
    query: &SanitizedTrackQuery,
    candidates: Vec<TrackCandidate>,
    strictness: MatchStrictness,
) -> Vec<ScoredCandidate> {
    let q_artist = normalize_for_match(&query.artist);
    let q_title = normalize_for_match(&query.title);
    let q_album = query
        .album
        .as_deref()
        .map(normalize_for_match)
        .filter(|s| !s.is_empty());

    let normal_floor = strictness.normal_min_sim();
    let swapped_floor = strictness.swapped_min_sim();
    let min_score = strictness.min_accept_score();

    let mut scored = Vec::new();
    for (idx, candidate) in candidates.into_iter().enumerate() {
        let c_artist_clean = strip_search_noise(&candidate.artist);
        let c_title_clean = strip_search_noise(&candidate.title);
        let c_artist = normalize_for_match(&c_artist_clean);
        let c_title = normalize_for_match(&c_title_clean);
        if c_artist.is_empty() || c_title.is_empty() {
            continue;
        }

        let normal_artist = jaro_winkler(&q_artist, &c_artist);
        let normal_title = jaro_winkler(&q_title, &c_title);
        let normal_ok = normal_artist >= normal_floor && normal_title >= normal_floor;

        let swapped_artist = jaro_winkler(&q_title, &c_artist);
        let swapped_title = jaro_winkler(&q_artist, &c_title);
        let swapped_ok = swapped_artist >= swapped_floor && swapped_title >= swapped_floor;

        let (artist_sim, title_sim, matched_swapped) = match (normal_ok, swapped_ok) {
            (true, true) => {
                if (normal_artist + normal_title) >= (swapped_artist + swapped_title) {
                    (normal_artist, normal_title, false)
                } else {
                    (swapped_artist, swapped_title, true)
                }
            }
            (true, false) => (normal_artist, normal_title, false),
            (false, true) => (swapped_artist, swapped_title, true),
            (false, false) => continue,
        };

        let mut score = artist_sim * 35.0 + title_sim * 45.0;
        if artist_sim >= 0.99 {
            score += 10.0;
        }
        if title_sim >= 0.99 {
            score += 10.0;
        }

        if let (Some(qa), Some(ca)) = (q_album.as_deref(), candidate.album.as_deref()) {
            let ca_norm = normalize_for_match(ca);
            if !ca_norm.is_empty() {
                let alb_sim = jaro_winkler(qa, &ca_norm);
                if alb_sim >= 0.90 {
                    score += 12.0;
                } else if alb_sim >= 0.75 {
                    score += 5.0;
                }
            }
        }

        score += match candidate.release_type {
            CandidateReleaseType::Single => 10.0,
            CandidateReleaseType::Album => 8.0,
            CandidateReleaseType::Ep => 4.0,
            CandidateReleaseType::Compilation => -80.0,
            CandidateReleaseType::Unknown => 0.0,
        };

        score -= compute_variant_penalty(query, &candidate);

        if score >= min_score {
            scored.push((
                idx,
                ScoredCandidate {
                    candidate,
                    score,
                    matched_swapped,
                },
            ));
        }
    }

    scored.sort_by(|(idx_a, a), (idx_b, b)| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| idx_a.cmp(idx_b))
    });

    scored.into_iter().map(|(_, s)| s).collect()
}

fn compute_variant_penalty(query: &SanitizedTrackQuery, candidate: &TrackCandidate) -> f64 {
    let artist_norm = normalize_for_match(&candidate.artist);
    let title_norm = normalize_for_match(&candidate.title);
    let album_norm = candidate
        .album
        .as_deref()
        .map(normalize_for_match)
        .unwrap_or_default();

    let combined = format!(" {artist_norm} {title_norm} {album_norm} ");
    let mut penalty = 0.0;

    if HARD_BAD_TOKENS
        .iter()
        .any(|tok| contains_phrase(&combined, tok))
    {
        penalty += 90.0;
    }

    if COMPILATION_TOKENS
        .iter()
        .any(|tok| contains_phrase(&combined, tok))
    {
        penalty += 80.0;
    }

    if !query.variants.live && contains_phrase(&combined, "live") {
        penalty += 80.0;
    }
    if !query.variants.remix && contains_phrase(&combined, "remix") {
        penalty += 80.0;
    }
    if !query.variants.demo && contains_phrase(&combined, "demo") {
        penalty += 80.0;
    }
    if !query.variants.acoustic && contains_phrase(&combined, "acoustic") {
        penalty += 45.0;
    }
    if !query.variants.instrumental && contains_phrase(&combined, "instrumental") {
        penalty += 75.0;
    }

    penalty
}

fn contains_phrase(padded_haystack: &str, phrase: &str) -> bool {
    let needle = format!(" {phrase} ");
    padded_haystack.contains(&needle)
}
