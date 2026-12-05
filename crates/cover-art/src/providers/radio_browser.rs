//! Stage 3: Radio-Browser dynamic mirror failover, URL-normalized `byurl`,
//! two-pass exact + similarity-gated station search, and homepage icon fallback.

use std::cmp::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use strsim::jaro_winkler;

use crate::config::MatchStrictness;
use crate::image_guard::ImageKind;
use crate::providers::homepage_icon::fetch_homepage_icon;
use crate::resilience::{LookupOutcome, ProviderGuard};
use crate::sanitize::normalize_for_match;
use crate::transport::{BodyCap, HttpFetch, Transport, fetch_validated_image};

const MIRROR_CACHE_TTL: Duration = Duration::from_hours(12);

#[derive(Debug, Deserialize)]
struct RbStationRecord {
    name: Option<String>,
    url: Option<String>,
    url_resolved: Option<String>,
    homepage: Option<String>,
    favicon: Option<String>,
    lastcheckok: Option<u8>,
    votes: Option<u64>,
    clickcount: Option<u64>,
}

/// Discovered Radio-Browser mirror pool with 12-hour refresh and sticky failover.
#[derive(Debug)]
pub struct MirrorPool {
    state: Mutex<MirrorPoolState>,
}

#[derive(Debug)]
struct MirrorPoolState {
    mirrors: Vec<Box<str>>,
    current_idx: usize,
    refreshed_at: Option<Instant>,
}

impl Default for MirrorPool {
    fn default() -> Self {
        Self {
            state: Mutex::new(MirrorPoolState {
                mirrors: Vec::new(),
                current_idx: 0,
                refreshed_at: None,
            }),
        }
    }
}

impl MirrorPool {
    /// Creates an empty [`MirrorPool`] (populates lazily on first query).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns ordered mirror hostnames starting with the current healthy mirror.
    pub fn ordered_mirrors(&self, transport: &dyn Transport) -> Vec<Box<str>> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let needs_refresh = guard.mirrors.is_empty()
            || guard
                .refreshed_at
                .is_none_or(|t| t.elapsed() >= MIRROR_CACHE_TTL);
        if needs_refresh {
            let mut discovered = transport.discover_radio_browser_mirrors();
            if !discovered.is_empty() {
                shuffle_mirrors(&mut discovered);
                guard.mirrors = discovered;
                guard.current_idx = 0;
                guard.refreshed_at = Some(Instant::now());
            }
        }
        if guard.mirrors.is_empty() {
            return Vec::new();
        }
        let len = guard.mirrors.len();
        let start = guard.current_idx % len;
        let mut out = Vec::with_capacity(len);
        for offset in 0..len {
            out.push(guard.mirrors[(start + offset) % len].clone());
        }
        out
    }

    /// Marks `mirror` as healthy so subsequent calls stick to it.
    pub fn mark_healthy(&self, mirror: &str) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(idx) = guard.mirrors.iter().position(|m| m.as_ref() == mirror) {
            guard.current_idx = idx;
        }
    }
}

/// Outcome of a Radio-Browser `byurl` identity + logo lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationLookupHit {
    /// Human-readable station name.
    pub name: Box<str>,
    /// Validated `>= 64x64` station logo bytes, if found.
    pub image_bytes: Option<Vec<u8>>,
}

/// Cleans trailing format suffixes like `(HLS)` or `[SomaFM]` and `: ...`
/// from a station name before querying Radio-Browser.
#[must_use]
pub fn clean_station_query(raw: &str) -> String {
    let before_paren = raw.split(['(', '[']).next().unwrap_or(raw);
    before_paren
        .split(':')
        .next()
        .unwrap_or(before_paren)
        .trim()
        .to_string()
}

/// Normalizes a stream URL for comparison (scheme-insensitive `http`/`https`,
/// lowercase host, strips default `:80`/`:443` ports and trailing `/`).
#[must_use]
pub fn normalize_stream_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);

    let (authority, rest) = match without_scheme.find(['/', '?', '#']) {
        Some(idx) => (&without_scheme[..idx], &without_scheme[idx..]),
        None => (without_scheme, ""),
    };

    let host_lower = authority.to_ascii_lowercase();
    let host_clean = host_lower
        .strip_suffix(":80")
        .or_else(|| host_lower.strip_suffix(":443"))
        .unwrap_or(&host_lower);

    let path_clean = rest.trim_end_matches('/');
    format!("{host_clean}{path_clean}")
}

/// Extracts a coarse registrable domain (`example.com`) from a URL host.
#[must_use]
pub fn registrable_domain(url: &str) -> Option<String> {
    let after_scheme = url.split("://").nth(1).unwrap_or(url);
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let host = host_port.split(':').next()?.to_ascii_lowercase();
    let parts: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        Some(format!(
            "{}.{}",
            parts[parts.len() - 2],
            parts[parts.len() - 1]
        ))
    } else if parts.len() == 1 {
        Some(parts[0].to_string())
    } else {
        None
    }
}

/// Looks up station identity + logo by stream URL via `/json/stations/byurl`,
/// following at most one `HEAD` redirect if the initial URL returns empty.
#[must_use]
pub fn lookup_by_url(
    transport: &dyn Transport,
    pool: &MirrorPool,
    guard: &ProviderGuard,
    stream_url: &str,
    user_agent: &str,
    homepage_fallback: bool,
) -> LookupOutcome<StationLookupHit> {
    match query_byurl_once(
        transport,
        pool,
        guard,
        stream_url,
        user_agent,
        homepage_fallback,
    ) {
        LookupOutcome::Hit(hit) => LookupOutcome::Hit(hit),
        LookupOutcome::TransientError => LookupOutcome::TransientError,
        LookupOutcome::NotFound => {
            if let Some(redirected) = transport.head_redirect_target(stream_url, user_agent)
                && normalize_stream_url(&redirected) != normalize_stream_url(stream_url)
            {
                return query_byurl_once(
                    transport,
                    pool,
                    guard,
                    &redirected,
                    user_agent,
                    homepage_fallback,
                );
            }
            LookupOutcome::NotFound
        }
    }
}

fn query_byurl_once(
    transport: &dyn Transport,
    pool: &MirrorPool,
    guard: &ProviderGuard,
    stream_url: &str,
    user_agent: &str,
    homepage_fallback: bool,
) -> LookupOutcome<StationLookupHit> {
    let body = match fetch_with_mirror_failover(
        transport,
        pool,
        guard,
        "/json/stations/byurl",
        &[("url", stream_url)],
        user_agent,
    ) {
        LookupOutcome::Hit(b) => b,
        LookupOutcome::NotFound => return LookupOutcome::NotFound,
        LookupOutcome::TransientError => return LookupOutcome::TransientError,
    };

    let Ok(mut records) = serde_json::from_slice::<Vec<RbStationRecord>>(&body) else {
        return LookupOutcome::NotFound;
    };
    let expected_norm = normalize_stream_url(stream_url);
    records.retain(|st| {
        let url_matches = [st.url.as_deref(), st.url_resolved.as_deref()]
            .into_iter()
            .flatten()
            .any(|u| normalize_stream_url(u) == expected_norm);
        url_matches && st.name.as_deref().is_some_and(|n| !n.trim().is_empty())
    });

    if records.is_empty() {
        return LookupOutcome::NotFound;
    }

    records.sort_by(rank_station_records);
    let best = &records[0];
    let name = best.name.as_deref().unwrap_or("").trim();
    let (image_bytes, _) =
        resolve_station_record_logo(transport, best, user_agent, homepage_fallback);

    LookupOutcome::Hit(StationLookupHit {
        name: Box::from(name),
        image_bytes,
    })
}

/// Two-pass Radio-Browser station logo lookup by name:
/// 1. `nameExact=true` (`limit=5`)
/// 2. Partial fallback (`limit=10`) scored locally with `jaro_winkler` + domain bonus.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "two-pass exact + similarity-gated station search with explicit dependency injection"
)]
pub fn lookup_station_logo_by_name(
    transport: &dyn Transport,
    pool: &MirrorPool,
    guard: &ProviderGuard,
    station_name: &str,
    stream_url_hint: Option<&str>,
    strictness: MatchStrictness,
    user_agent: &str,
    homepage_fallback: bool,
) -> LookupOutcome<Vec<u8>> {
    let cleaned = clean_station_query(station_name);
    if cleaned.is_empty() {
        return LookupOutcome::NotFound;
    }

    let mut saw_transient = false;

    // Pass 1: exact name match
    let exact_params = [
        ("name", cleaned.as_str()),
        ("nameExact", "true"),
        ("hidebroken", "true"),
        ("order", "clickcount"),
        ("reverse", "true"),
        ("limit", "5"),
    ];
    match fetch_with_mirror_failover(
        transport,
        pool,
        guard,
        "/json/stations/search",
        &exact_params,
        user_agent,
    ) {
        LookupOutcome::Hit(body) => {
            if let Ok(mut records) = serde_json::from_slice::<Vec<RbStationRecord>>(&body) {
                records.sort_by(rank_station_records);
                for st in &records {
                    let (bytes_opt, img_transient) =
                        resolve_station_record_logo(transport, st, user_agent, homepage_fallback);
                    saw_transient |= img_transient;
                    if let Some(bytes) = bytes_opt {
                        return LookupOutcome::Hit(bytes);
                    }
                }
            }
        }
        LookupOutcome::TransientError => return LookupOutcome::TransientError,
        LookupOutcome::NotFound => {}
    }

    // Pass 2: similarity-gated partial search
    let partial_params = [
        ("name", cleaned.as_str()),
        ("hidebroken", "true"),
        ("order", "clickcount"),
        ("reverse", "true"),
        ("limit", "10"),
    ];
    let body = match fetch_with_mirror_failover(
        transport,
        pool,
        guard,
        "/json/stations/search",
        &partial_params,
        user_agent,
    ) {
        LookupOutcome::Hit(b) => b,
        LookupOutcome::NotFound if saw_transient => return LookupOutcome::TransientError,
        LookupOutcome::NotFound => return LookupOutcome::NotFound,
        LookupOutcome::TransientError => return LookupOutcome::TransientError,
    };

    let Ok(records) = serde_json::from_slice::<Vec<RbStationRecord>>(&body) else {
        return LookupOutcome::NotFound;
    };

    let target_norm = normalize_for_match(&cleaned);
    let hint_domain = stream_url_hint.and_then(registrable_domain);
    let min_sim = strictness.station_min_sim();

    let mut scored: Vec<(f64, RbStationRecord)> = records
        .into_iter()
        .filter_map(|st| {
            let st_name = st.name.as_deref()?.trim();
            let st_clean = clean_station_query(st_name);
            let st_norm = normalize_for_match(&st_clean);
            if st_norm.is_empty() {
                return None;
            }
            let mut sim = jaro_winkler(&target_norm, &st_norm);
            if let Some(ref hd) = hint_domain {
                let shares_domain = [
                    st.url.as_deref(),
                    st.url_resolved.as_deref(),
                    st.homepage.as_deref(),
                ]
                .into_iter()
                .flatten()
                .filter_map(registrable_domain)
                .any(|d| &d == hd);
                if shares_domain {
                    sim += 0.15;
                }
            }
            (sim >= min_sim).then_some((sim, st))
        })
        .collect();

    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    for (_, st) in scored {
        let (bytes_opt, img_transient) =
            resolve_station_record_logo(transport, &st, user_agent, homepage_fallback);
        saw_transient |= img_transient;
        if let Some(bytes) = bytes_opt {
            return LookupOutcome::Hit(bytes);
        }
    }

    if saw_transient {
        LookupOutcome::TransientError
    } else {
        LookupOutcome::NotFound
    }
}

fn fetch_with_mirror_failover(
    transport: &dyn Transport,
    pool: &MirrorPool,
    guard: &ProviderGuard,
    path: &str,
    params: &[(&str, &str)],
    user_agent: &str,
) -> LookupOutcome<Vec<u8>> {
    let mirrors = pool.ordered_mirrors(transport);
    if mirrors.is_empty() {
        return LookupOutcome::TransientError;
    }

    let mut attempted = false;
    let mut saw_transient = false;
    let mut last_retry_after = None;
    for mirror in mirrors {
        if !guard.acquire_blocking() {
            saw_transient = true;
            break;
        }
        attempted = true;
        let url = format!("https://{mirror}{path}");
        match transport.get(&url, params, user_agent, None, BodyCap::Json) {
            HttpFetch::TransportError => {
                saw_transient = true;
            }
            HttpFetch::Response(resp) => {
                if resp.status == 403 || resp.status == 429 || resp.status >= 500 {
                    saw_transient = true;
                    last_retry_after = resp.retry_after.or(last_retry_after);
                    continue;
                }
                if resp.status == 200 {
                    guard.record_success();
                    pool.mark_healthy(mirror.as_ref());
                    return LookupOutcome::Hit(resp.body);
                }
            }
        }
    }

    if saw_transient {
        if attempted {
            guard.record_transient_failure(last_retry_after);
        }
        LookupOutcome::TransientError
    } else {
        LookupOutcome::NotFound
    }
}

fn resolve_station_record_logo(
    transport: &dyn Transport,
    st: &RbStationRecord,
    user_agent: &str,
    homepage_fallback: bool,
) -> (Option<Vec<u8>>, bool) {
    let mut saw_transient = false;
    if let Some(favicon) = st
        .favicon
        .as_deref()
        .map(str::trim)
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
    {
        let (img_opt, transient) =
            fetch_validated_image(transport, favicon, user_agent, ImageKind::StationLogo, None);
        saw_transient |= transient;
        if let Some(img) = img_opt {
            return (Some(img.bytes), false);
        }
    }

    if homepage_fallback
        && let Some(homepage) = st.homepage.as_deref()
        && let Some(img) = fetch_homepage_icon(transport, homepage, user_agent)
    {
        return (Some(img.bytes), false);
    }

    (None, saw_transient)
}

fn rank_station_records(a: &RbStationRecord, b: &RbStationRecord) -> Ordering {
    let score = |st: &RbStationRecord| {
        let ok = u64::from(st.lastcheckok == Some(1));
        let has_fav = u64::from(
            st.favicon
                .as_deref()
                .is_some_and(|u| u.trim().starts_with("http")),
        );
        let popularity = st
            .votes
            .unwrap_or(0)
            .saturating_add(st.clickcount.unwrap_or(0));
        (ok, has_fav, popularity)
    };
    score(b).cmp(&score(a))
}

fn shuffle_mirrors(mirrors: &mut [Box<str>]) {
    if mirrors.len() <= 1 {
        return;
    }
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0x9E37_79B9_7F4A_7C15_u64, |d| d.as_nanos() as u64);
    for idx in (1..mirrors.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let swap_idx = (seed as usize) % (idx + 1);
        mirrors.swap(idx, swap_idx);
    }
}
