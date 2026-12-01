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

/// Splits an EXTINF label into the station name and its trailing
/// parenthesised technical info (`(FLAC)`, `(ICY MP3)`, `(AAC 320k)`).
///
/// The name is trimmed; whitespace-separated info tokens are joined with
/// `" - "` (`"ICY MP3"` → `"ICY - MP3"`). A bare `"Live"` qualifier is
/// discarded because every playlist entry is a live stream, so it carries
/// no information. Labels with no trailing parenthesised suffix return
/// `(name, None)`.
///
/// # Examples
/// ```
/// use speaker_mpd::split_station_label;
///
/// let (name, info) = split_station_label("Radio Paradise Main Mix (FLAC)");
/// assert_eq!(&*name, "Radio Paradise Main Mix");
/// assert_eq!(info.as_deref(), Some("FLAC"));
/// ```
#[must_use]
pub fn split_station_label(label: &str) -> (Box<str>, Option<Box<str>>) {
    let label = label.trim();
    if let Some(open) = label.rfind('(')
        && label.ends_with(')')
    {
        let name = label[..open].trim();
        let info = label[open + 1..label.len() - 1].trim();
        if !name.is_empty() && !info.is_empty() {
            if info.eq_ignore_ascii_case("live") {
                return (name.into(), None);
            }
            let info = info.split_whitespace().collect::<Vec<_>>().join(" - ");
            return (name.into(), Some(info.into()));
        }
    }
    (label.into(), None)
}

/// Returns `true` when `value` is an absolute URL with a valid URI scheme.
///
/// M3U `#EXTINF` titles are occasionally URLs themselves; such a title must
/// never be rendered verbatim in the UI. Detection stays on the domain type so
/// every caller shares the same rule.
#[must_use]
pub fn is_url_like(value: &str) -> bool {
    let Some((scheme, rest)) = value.trim().split_once("://") else {
        return false;
    };
    !scheme.is_empty()
        && !rest.is_empty()
        && scheme.chars().enumerate().all(|(i, c)| {
            if i == 0 {
                c.is_ascii_alphabetic()
            } else {
                c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
            }
        })
}

/// Neutral human label for stream URIs with no displayable authority.
///
/// Never let a raw URL leak into a station row just because the authority is
/// malformed (e.g. `http://:8000/`).
pub const UNKNOWN_STATION_LABEL: &str = "Unknown station";

/// Extracts a display label from a stream URL's host.
///
/// Strips the scheme, path/query/fragment, userinfo, port, and a leading
/// `www.`. IPv6 literal brackets are preserved (`[::1]`). A malformed or
/// empty URI with no displayable host yields [`UNKNOWN_STATION_LABEL`], never
/// the raw URL or an empty label (which would violate the non-empty
/// `StationIdentity::display_name` invariant).
///
/// # Examples
/// ```
/// use speaker_mpd::host_display;
/// assert_eq!(host_display("https://stream.zeno.fm/abc").as_ref(), "stream.zeno.fm");
/// assert_eq!(host_display("http://u@h.example:8000/x").as_ref(), "h.example");
/// assert_eq!(host_display("http://:8000/").as_ref(), "Unknown station");
/// assert_eq!(
///     host_display("http://[fe80::1%eth0]:8000/s").as_ref(),
///     "[fe80::1]"
/// );
/// assert_eq!(host_display("").as_ref(), "Unknown station");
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
    // IPv6 zone IDs are link-local interface names, not station branding.
    // Keep the bracketed address without the `%iface` suffix so the label is
    // neither a raw URL nor interface metadata.
    if host.starts_with('[')
        && let Some(percent) = host.find('%')
    {
        let mut label = String::from(&host[..percent]);
        if host[percent..].contains(']') {
            label.push(']');
        }
        let label = label.trim();
        return Box::from(if label.is_empty() {
            UNKNOWN_STATION_LABEL
        } else {
            label
        });
    }
    let host = host.strip_prefix("www.").unwrap_or(host).trim();
    if host.is_empty() {
        // `StationIdentity::display_name` is documented as always non-empty.
        // An empty/malformed URI must not leak an empty label into the UI, so
        // even a blank input gets the same human-readable sentinel.
        return Box::from(UNKNOWN_STATION_LABEL);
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
    url: Option<String>,
    url_resolved: Option<String>,
}

/// Parses a Radio-Browser `/json/stations/byurl?url=…` response into
/// `(name, favicon_url)` for the station whose returned URL matches `expected`.
///
/// The fuzzy `/json/stations/search?url=…` endpoint can return unrelated
/// stations for an unregistered stream URL, so a record is accepted only when
/// its `url` or `url_resolved` field matches the queried URL (ASCII-case
/// insensitive, surrounding whitespace trimmed). `favicon_url` is `Some` only
/// when it is a non-empty `http(s)` URL.
///
/// # Examples
/// ```
/// use speaker_mpd::parse_radio_browser_by_url;
/// let json = br#"[{"name":"Radio Paradise","url":"https://rp.example/flac","favicon":"https://x/y.png"}]"#;
/// assert_eq!(
///     parse_radio_browser_by_url(json, "https://rp.example/flac"),
///     Some(("Radio Paradise".into(), Some("https://x/y.png".into())))
/// );
/// assert_eq!(parse_radio_browser_by_url(json, "https://other.example/"), None);
/// ```
#[must_use]
pub fn parse_radio_browser_by_url(
    json: &[u8],
    expected_url: &str,
) -> Option<(String, Option<String>)> {
    let stations: Vec<RadioBrowserByUrlStation> = serde_json::from_slice(json).ok()?;
    let expected = expected_url.trim();
    for station in stations {
        let matches = [station.url.as_deref(), station.url_resolved.as_deref()]
            .into_iter()
            .flatten()
            .any(|url| url.trim().eq_ignore_ascii_case(expected));
        if !matches {
            continue;
        }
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
