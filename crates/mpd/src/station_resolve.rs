//! Human-readable station identity resolution for bare stream URLs.
//!
//! Playlist entries often carry only a stream URL (or a `#EXTINF` title that
//! is itself a URL). This module provides the domain types and pure helpers
//! backing [`crate::StreamArtResolver::resolve_station_identity`]:
//! a three-tier waterfall (manifest rule → Radio-Browser by-URL → hostname
//! fallback) that guarantees every station row can show a human label instead
//! of a raw URL.

use serde::{Deserialize, Serialize};

/// Which waterfall tier produced a [`StationIdentity`] display name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StationNameSource {
    /// `stations.toml` rule whose `url_match` matched the stream URL.
    Manifest,
    /// Radio-Browser lookup by stream URL.
    RadioBrowser,
    /// Hostname extracted from the stream URL (last-resort fallback).
    FallbackHost,
}

/// Resolved human-readable identity for a radio station stream URL.
///
/// `display_name` is always non-empty: the [`StationNameSource::FallbackHost`]
/// tier guarantees a label even when every network lookup fails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StationIdentity {
    /// Human-readable station name (never a raw URL).
    pub display_name: Box<str>,
    /// Raw encoded station logo bytes (JPEG/PNG/WebP), if resolved in the
    /// same pass (Radio-Browser favicon tier).
    pub image_bytes: Option<Vec<u8>>,
    /// Waterfall tier that produced `display_name`.
    pub name_source: StationNameSource,
}

/// Extracts a display label from a stream URL's host.
///
/// Strips the scheme, path/query/fragment, userinfo, port, and a leading
/// `www.`. IPv6 literal brackets are preserved (`[::1]`). Returns the
/// original `url` when nothing displayable remains.
///
/// # Examples
/// ```
/// use speaker_mpd::host_display;
/// assert_eq!(host_display("https://stream.zeno.fm/abc").as_ref(), "stream.zeno.fm");
/// assert_eq!(host_display("http://u@h.example:8000/x").as_ref(), "h.example");
/// ```
#[must_use]
pub fn host_display(url: &str) -> Box<str> {
    let after_scheme = match url.find("://") {
        Some(idx) => &url[idx + 3..],
        None => url,
    };
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let host_port = match authority.rfind('@') {
        Some(idx) => &authority[idx + 1..],
        None => authority,
    };
    let host = strip_port(host_port);
    let host = host.strip_prefix("www.").unwrap_or(host).trim();
    if host.is_empty() {
        return Box::from(url);
    }
    Box::from(host)
}

/// Cuts a `host:port` authority at the port separator, keeping `[ipv6]`
/// bracket contents intact (the closing bracket terminates the host).
fn strip_port(host_port: &str) -> &str {
    if let Some(open) = host_port.find('[') {
        return match host_port[open..].find(']') {
            Some(close) => &host_port[..=open + close],
            None => host_port,
        };
    }
    match host_port.find(':') {
        Some(idx) => &host_port[..idx],
        None => host_port,
    }
}

/// Undoes regex-literal escaping so a manifest `name_match` pattern becomes a
/// display label: `1\.FM\ -\ Blues` → `1.FM - Blues`. A lone trailing
/// backslash is dropped; the result is trimmed.
///
/// # Examples
/// ```
/// use speaker_mpd::unescape_regex_literal;
/// assert_eq!(unescape_regex_literal(r"1\.FM\ -\ Blues").as_ref(), "1.FM - Blues");
/// ```
#[must_use]
pub fn unescape_regex_literal(raw: &str) -> Box<str> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            // Escape: keep the next character literally; a lone trailing
            // backslash is dropped.
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    Box::from(out.trim())
}

/// Raw Radio-Browser station fields needed from a by-URL search response.
#[derive(Debug, Deserialize)]
struct RadioBrowserByUrlStation {
    name: Option<String>,
    favicon: Option<String>,
}

/// Parses a Radio-Browser `/json/stations/search?…` response (a JSON array)
/// into `(name, favicon_url)` for the first station with a non-empty name.
///
/// `favicon_url` is `Some` only when it is a non-empty `http(s)` URL.
/// Returns `None` when the payload is not valid JSON or no station has a name.
///
/// # Examples
/// ```
/// use speaker_mpd::parse_radio_browser_by_url;
/// let json = br#"[{"name":"Radio Paradise","favicon":"https://x/y.png"}]"#;
/// assert_eq!(
///     parse_radio_browser_by_url(json),
///     Some(("Radio Paradise".into(), Some("https://x/y.png".into())))
/// );
/// ```
#[must_use]
pub fn parse_radio_browser_by_url(json: &[u8]) -> Option<(String, Option<String>)> {
    let stations: Vec<RadioBrowserByUrlStation> = serde_json::from_slice(json).ok()?;
    for station in stations {
        let name = station.name.unwrap_or_default();
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let favicon = station
            .favicon
            .map(|f| f.trim().to_string())
            .filter(|f| f.starts_with("http://") || f.starts_with("https://"));
        return Some((name.to_string(), favicon));
    }
    None
}
