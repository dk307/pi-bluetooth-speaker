//! Tertiary track artwork provider: `MusicBrainz` WS/2 + Cover Art Archive (CAA).

use serde::Deserialize;

use crate::resilience::{LookupOutcome, ProviderGuard};
use crate::sanitize::SanitizedTrackQuery;
use crate::scoring::{CandidateReleaseType, TrackCandidate, TrackProvider};
use crate::transport::{BodyCap, HttpFetch, Transport};

const MUSICBRAINZ_RECORDING_URL: &str = "https://musicbrainz.org/ws/2/recording/";
const CAA_BASE_URL: &str = "https://coverartarchive.org";

#[derive(Debug, Deserialize)]
struct MbRecordingSearchResponse {
    #[serde(default)]
    recordings: Vec<MbRecording>,
}

#[derive(Debug, Deserialize)]
struct MbRecording {
    title: Option<String>,
    #[serde(rename = "artist-credit", default)]
    artist_credit: Vec<MbArtistCredit>,
    #[serde(default)]
    releases: Vec<MbRelease>,
}

#[derive(Debug, Deserialize)]
struct MbArtistCredit {
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MbRelease {
    id: Option<String>,
    title: Option<String>,
    status: Option<String>,
    #[serde(rename = "release-group")]
    release_group: Option<MbReleaseGroup>,
}

#[derive(Debug, Deserialize)]
struct MbReleaseGroup {
    id: Option<String>,
    #[serde(rename = "primary-type")]
    primary_type: Option<String>,
    #[serde(rename = "secondary-types", default)]
    secondary_types: Vec<String>,
}

/// Escapes Lucene query special characters (such as `/` in `AC/DC`) prior to
/// wrapping a phrase in quotes for `MusicBrainz` WS/2.
#[must_use]
pub fn escape_lucene_phrase(input: &str) -> String {
    const SPECIALS: &[char] = &[
        '+', '-', '&', '|', '!', '(', ')', '{', '}', '[', ']', '^', '"', '~', '*', '?', ':', '\\',
        '/',
    ];
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if SPECIALS.contains(&ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Queries `MusicBrainz` WS/2 recordings (with `<= 1 req/s` guard and contactable
/// `User-Agent`) and maps matching releases to Cover Art Archive URLs.
pub fn search_musicbrainz(
    transport: &dyn Transport,
    guard: &ProviderGuard,
    query: &SanitizedTrackQuery,
    user_agent: &str,
) -> LookupOutcome<Vec<TrackCandidate>> {
    if !guard.acquire_blocking() {
        return LookupOutcome::TransientError;
    }

    let escaped_title = escape_lucene_phrase(&query.title);
    let escaped_artist = escape_lucene_phrase(&query.artist);
    let lucene_query = format!("recording:\"{escaped_title}\" AND artistname:\"{escaped_artist}\"");
    let params = [
        ("query", lucene_query.as_str()),
        ("fmt", "json"),
        ("limit", "10"),
    ];

    match transport.get(
        MUSICBRAINZ_RECORDING_URL,
        &params,
        user_agent,
        None,
        BodyCap::Json,
    ) {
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

            let Ok(parsed) = serde_json::from_slice::<MbRecordingSearchResponse>(&resp.body) else {
                guard.record_transient_failure(None);
                return LookupOutcome::TransientError;
            };
            guard.record_success();

            let mut candidates = Vec::new();
            for rec in parsed.recordings {
                if let Some(c) = recording_to_candidate(rec) {
                    candidates.push(c);
                }
            }
            if candidates.is_empty() {
                LookupOutcome::NotFound
            } else {
                LookupOutcome::Hit(candidates)
            }
        }
    }
}

fn recording_to_candidate(rec: MbRecording) -> Option<TrackCandidate> {
    let title = rec.title?.trim().to_string();
    let artist = rec
        .artist_credit
        .first()
        .and_then(|ac| ac.name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    if title.is_empty() {
        return None;
    }

    let release = rec
        .releases
        .iter()
        .find(|r| {
            r.status
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("official"))
                && !is_compilation_release(r)
        })
        .or_else(|| rec.releases.iter().find(|r| !is_compilation_release(r)))
        .or_else(|| rec.releases.first())?;

    let release_id = release.id.as_deref()?.trim();
    if release_id.is_empty() {
        return None;
    }

    let release_type = classify_release(release);
    let preview_url = format!("{CAA_BASE_URL}/release/{release_id}/front-250");
    let hires_url = format!("{CAA_BASE_URL}/release/{release_id}/front-500");

    let mut fallback_urls = Vec::new();
    if let Some(rg_id) = release
        .release_group
        .as_ref()
        .and_then(|rg| rg.id.as_deref())
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        fallback_urls.push(Box::from(format!(
            "{CAA_BASE_URL}/release-group/{rg_id}/front-500"
        )));
    }

    Some(TrackCandidate {
        provider: TrackProvider::MusicBrainz,
        artist: Box::from(artist),
        title: Box::from(title),
        album: release
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Box::<str>::from),
        release_type,
        preview_url: Box::from(preview_url),
        hires_url: Box::from(hires_url),
        fallback_urls,
    })
}

fn is_compilation_release(rel: &MbRelease) -> bool {
    rel.release_group.as_ref().is_some_and(|rg| {
        rg.secondary_types
            .iter()
            .any(|t| t.eq_ignore_ascii_case("compilation") || t.eq_ignore_ascii_case("live"))
    })
}

fn classify_release(rel: &MbRelease) -> CandidateReleaseType {
    let Some(rg) = rel.release_group.as_ref() else {
        return CandidateReleaseType::Unknown;
    };
    if rg
        .secondary_types
        .iter()
        .any(|t| t.eq_ignore_ascii_case("compilation"))
    {
        return CandidateReleaseType::Compilation;
    }
    match rg
        .primary_type
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("single") => CandidateReleaseType::Single,
        Some("album") => CandidateReleaseType::Album,
        Some("ep") => CandidateReleaseType::Ep,
        _ => CandidateReleaseType::Unknown,
    }
}
