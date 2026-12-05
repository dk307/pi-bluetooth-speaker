//! Primary track artwork provider: Deezer Public Search API.

use serde::Deserialize;

use crate::resilience::{LookupOutcome, ProviderGuard};
use crate::sanitize::SanitizedTrackQuery;
use crate::scoring::{CandidateReleaseType, TrackCandidate, TrackProvider};
use crate::transport::{BodyCap, HttpFetch, Transport};

const DEEZER_SEARCH_URL: &str = "https://api.deezer.com/search";

#[derive(Debug, Deserialize)]
struct DeezerSearchResponse {
    #[serde(default)]
    data: Vec<DeezerTrack>,
    total: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct DeezerTrack {
    title: Option<String>,
    artist: Option<DeezerArtist>,
    album: Option<DeezerAlbum>,
}

#[derive(Debug, Deserialize)]
struct DeezerArtist {
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DeezerAlbum {
    title: Option<String>,
    cover_medium: Option<String>,
    cover_big: Option<String>,
    cover_xl: Option<String>,
}

/// Queries Deezer for up to 10 track candidates.
///
/// Tries structured `artist:"..." track:"..."` first; if `total: 0` or empty,
/// falls back to unstructured `<artist> <title>` (never artist-only).
pub fn search_deezer(
    transport: &dyn Transport,
    guard: &ProviderGuard,
    query: &SanitizedTrackQuery,
    user_agent: &str,
) -> LookupOutcome<Vec<TrackCandidate>> {
    let artist_q = query.artist.replace('"', " ");
    let title_q = query.title.replace('"', " ");
    let structured_q = format!("artist:\"{artist_q}\" track:\"{title_q}\"");

    match query_once(transport, guard, &structured_q, true, user_agent) {
        LookupOutcome::Hit(list) if !list.is_empty() => LookupOutcome::Hit(list),
        LookupOutcome::TransientError => LookupOutcome::TransientError,
        LookupOutcome::Hit(_) | LookupOutcome::NotFound => {
            let unstructured_q = format!("{} {}", query.artist, query.title);
            query_once(transport, guard, &unstructured_q, false, user_agent)
        }
    }
}

fn query_once(
    transport: &dyn Transport,
    guard: &ProviderGuard,
    q: &str,
    strict: bool,
    user_agent: &str,
) -> LookupOutcome<Vec<TrackCandidate>> {
    if !guard.acquire_blocking() {
        return LookupOutcome::TransientError;
    }

    let params: Vec<(&str, &str)> = if strict {
        vec![("q", q), ("limit", "10"), ("strict", "on")]
    } else {
        vec![("q", q), ("limit", "10")]
    };

    match transport.get(DEEZER_SEARCH_URL, &params, user_agent, None, BodyCap::Json) {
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

            let Ok(parsed) = serde_json::from_slice::<DeezerSearchResponse>(&resp.body) else {
                guard.record_transient_failure(None);
                return LookupOutcome::TransientError;
            };
            guard.record_success();
            if parsed.total == Some(0) || parsed.data.is_empty() {
                return LookupOutcome::NotFound;
            }

            let candidates: Vec<TrackCandidate> =
                parsed.data.into_iter().filter_map(to_candidate).collect();
            if candidates.is_empty() {
                LookupOutcome::NotFound
            } else {
                LookupOutcome::Hit(candidates)
            }
        }
    }
}

fn to_candidate(item: DeezerTrack) -> Option<TrackCandidate> {
    let artist = item.artist?.name?.trim().to_string();
    let title = item.title?.trim().to_string();
    if artist.is_empty() || title.is_empty() {
        return None;
    }
    let album = item.album?;
    let album_title = album
        .title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let xl = album.cover_xl.filter(|u| is_http_url(u));
    let big = album.cover_big.filter(|u| is_http_url(u));
    let med = album.cover_medium.filter(|u| is_http_url(u));

    let hires_url = xl.clone().or_else(|| big.clone()).or_else(|| med.clone())?;
    let preview_url = med
        .or_else(|| big.clone())
        .unwrap_or_else(|| hires_url.clone());

    let mut fallback_urls = Vec::new();
    if let Some(b) = big
        && b != hires_url
    {
        fallback_urls.push(Box::from(b));
    }

    Some(TrackCandidate {
        provider: TrackProvider::Deezer,
        artist: Box::from(artist),
        title: Box::from(title),
        album: album_title.map(Box::<str>::from),
        release_type: CandidateReleaseType::Unknown,
        preview_url: Box::from(preview_url),
        hires_url: Box::from(hires_url),
        fallback_urls,
    })
}

fn is_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}
