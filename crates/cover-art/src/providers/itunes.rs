//! Secondary track artwork provider: Apple iTunes Search API.

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

use crate::resilience::{LookupOutcome, ProviderGuard};
use crate::sanitize::SanitizedTrackQuery;
use crate::scoring::{CandidateReleaseType, TrackCandidate, TrackProvider};
use crate::transport::{BodyCap, HttpFetch, Transport};

const ITUNES_SEARCH_URL: &str = "https://itunes.apple.com/search";

static ITUNES_DIM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\d+x\d+(?:bb|-\d+)?\.(jpg|jpeg|png|webp)$").expect("valid iTunes dim regex")
});

#[derive(Debug, Deserialize)]
struct ItunesSearchResponse {
    #[serde(default)]
    results: Vec<ItunesTrackResult>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItunesTrackResult {
    artist_name: Option<String>,
    track_name: Option<String>,
    collection_name: Option<String>,
    artwork_url100: Option<String>,
}

/// Queries iTunes Search API for up to 10 music track candidates.
pub fn search_itunes(
    transport: &dyn Transport,
    guard: &ProviderGuard,
    query: &SanitizedTrackQuery,
    user_agent: &str,
) -> LookupOutcome<Vec<TrackCandidate>> {
    if !guard.acquire_blocking() {
        return LookupOutcome::TransientError;
    }

    let term = format!("{} {}", query.artist, query.title);
    let params = [
        ("term", term.as_str()),
        ("media", "music"),
        ("entity", "song"),
        ("limit", "10"),
    ];

    match transport.get(ITUNES_SEARCH_URL, &params, user_agent, None, BodyCap::Json) {
        HttpFetch::TransportError => {
            guard.record_transient_failure(None);
            LookupOutcome::TransientError
        }
        HttpFetch::Response(resp) => {
            if resp.status == 403 || resp.status == 429 || resp.status >= 500 {
                guard.record_transient_failure(resp.retry_after);
                return LookupOutcome::TransientError;
            }
            if resp.status != 200 {
                return LookupOutcome::NotFound;
            }

            let Ok(parsed) = serde_json::from_slice::<ItunesSearchResponse>(&resp.body) else {
                guard.record_transient_failure(None);
                return LookupOutcome::TransientError;
            };
            guard.record_success();
            let candidates: Vec<TrackCandidate> = parsed
                .results
                .into_iter()
                .filter_map(to_candidate)
                .collect();
            if candidates.is_empty() {
                LookupOutcome::NotFound
            } else {
                LookupOutcome::Hit(candidates)
            }
        }
    }
}

/// Rewrites an iTunes `artworkUrl100` URL (including legacy `100x100-75.jpg`
/// variants) into `(hires_600, fallback_400, original)`.
#[must_use]
pub fn upgrade_itunes_artwork_url(raw_url: &str) -> (String, Option<String>) {
    let trimmed = raw_url.trim();
    if ITUNES_DIM_RE.is_match(trimmed) {
        let hi_600 = ITUNES_DIM_RE.replace(trimmed, "600x600bb.$1").into_owned();
        let hi_400 = ITUNES_DIM_RE.replace(trimmed, "400x400bb.$1").into_owned();
        return (hi_600, Some(hi_400));
    }
    (trimmed.to_string(), None)
}

fn to_candidate(item: ItunesTrackResult) -> Option<TrackCandidate> {
    let artist = item.artist_name?.trim().to_string();
    let title = item.track_name?.trim().to_string();
    let art_100 = item.artwork_url100?.trim().to_string();
    if artist.is_empty()
        || title.is_empty()
        || !(art_100.starts_with("http://") || art_100.starts_with("https://"))
    {
        return None;
    }

    let album = item
        .collection_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let release_type = match album.as_deref() {
        Some(a) if a.ends_with("- Single") => CandidateReleaseType::Single,
        Some(a) if a.ends_with("- EP") => CandidateReleaseType::Ep,
        Some(_) => CandidateReleaseType::Album,
        None => CandidateReleaseType::Unknown,
    };

    let (hires_url, mid_400) = upgrade_itunes_artwork_url(&art_100);
    let mut fallback_urls = Vec::new();
    if let Some(f400) = mid_400
        && f400 != hires_url
    {
        fallback_urls.push(Box::from(f400));
    }
    if art_100 != hires_url {
        fallback_urls.push(Box::from(art_100.as_str()));
    }

    Some(TrackCandidate {
        provider: TrackProvider::Itunes,
        artist: Box::from(artist),
        title: Box::from(title),
        album: album.map(Box::<str>::from),
        release_type,
        preview_url: Box::from(art_100),
        hires_url: Box::from(hires_url),
        fallback_urls,
    })
}
