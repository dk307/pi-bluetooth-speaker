//! Stage 1: Broadcast metadata sanitization, delimiter parsing, and Unicode normalization.
//!
//! Cleans messy `StreamTitle` / ID3 / AVRCP strings before any external API
//! request is issued, preventing jingles, commercials, station IDs, and
//! placeholder tags from triggering bogus cover-art matches.

use std::sync::LazyLock;

use deunicode::deunicode;
use regex::Regex;
use strsim::jaro_winkler;
use unicode_normalization::UnicodeNormalization;

static NON_MUSIC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(jingle|promo|advert|advertisement|commercial|sweeper|station[\s._-]?id|bumper|intermission|test|news\s*update|weather|traffic)\b",
    )
    .expect("valid static non-music regex")
});

static PLACEHOLDER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(unknown(\s+artist)?|various(\s+artists)?|n/?a|tba|id|none|-+)$")
        .expect("valid static placeholder regex")
});

static QUOTED_BY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\s*["“](.+?)["”]\s+by\s+(.+?)\s*$"#).expect("valid static quoted-by regex")
});

static LEADING_TRACK_NUM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*\d{1,2}\s*[.\-)]\s+").expect("valid track number regex"));

static TRAILING_NOISE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s*[\(\[]\s*(?:official\s*(?:music\s*)?(?:video|audio|lyric\s*video|visualizer)|lyrics?|4k|hd|hq|\d{4}\s*remaster(?:ed)?|remaster(?:ed)?(?:\s*\d{4})?|radio\s*edit|clean|explicit|ncs\s*release|album\s*version|single\s*version|mono|stereo)\s*[\)\]]\s*$",
    )
    .expect("valid trailing noise regex")
});

static UNBRACKETED_NOISE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s+-\s+(?:official\s*(?:video|audio)|lyric\s*video|remastered(?:\s*\d{4})?|\d{4}\s*remaster(?:ed)?)\s*$")
        .expect("valid unbracketed noise regex")
});

static FEAT_BRACKET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s*[\(\[]\s*(?:feat\.?|ft\.?|featuring|with)\s+[^\)\]]+[\)\]]")
        .expect("valid feat bracket regex")
});

static FEAT_INLINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s+(?:feat\.?|ft\.?|featuring)\s+.+$").expect("valid feat inline regex")
});

static VERSION_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:\d{4}\s*)?(?:remaster(?:ed)?|radio\s*edit|live|remix|acoustic|demo|deluxe|instrumental|clean|explicit|mono|stereo|single|edit|version)(?:\s*\d{4})?$",
    )
    .expect("valid version tag regex")
});

static MULTI_SPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("valid whitespace regex"));

/// Variant flags explicitly requested by the input stream title.
///
/// Used by Stage 2 scoring so a `(Live)` or `(Remix)` candidate is not
/// penalized when the broadcast itself requested that variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent requested track variant flags"
)]
pub struct RequestedVariants {
    /// Input explicitly requested a live recording.
    pub live: bool,
    /// Input explicitly requested a remix.
    pub remix: bool,
    /// Input explicitly requested an acoustic version.
    pub acoustic: bool,
    /// Input explicitly requested a demo.
    pub demo: bool,
    /// Input explicitly requested an instrumental.
    pub instrumental: bool,
}

impl RequestedVariants {
    fn from_raw(raw: &str) -> Self {
        let lower = raw.to_lowercase();
        Self {
            live: contains_word(&lower, "live"),
            remix: contains_word(&lower, "remix"),
            acoustic: contains_word(&lower, "acoustic"),
            demo: contains_word(&lower, "demo"),
            instrumental: contains_word(&lower, "instrumental"),
        }
    }
}

fn contains_word(haystack: &str, word: &str) -> bool {
    haystack
        .split(|c: char| !c.is_alphanumeric())
        .any(|tok| tok == word)
}

/// Sanitized track query ready for Stage 2 multi-provider lookup and scoring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedTrackQuery {
    /// Cleaned lead artist string for API queries.
    pub artist: Box<str>,
    /// Cleaned core track title for API queries.
    pub title: Box<str>,
    /// Optional album hint (e.g. from 3-dash `Artist - Title - Album` or ID3).
    pub album: Option<Box<str>>,
    /// Explicitly requested track variants preserved from raw metadata.
    pub variants: RequestedVariants,
}

impl SanitizedTrackQuery {
    /// Normalized cache key `(nfc_lower_artist, nfc_lower_title)` using full
    /// Unicode case folding instead of ASCII-only lowercasing.
    #[must_use]
    pub fn cache_key(&self) -> (Box<str>, Box<str>) {
        (
            normalize_cache_component(&self.artist),
            normalize_cache_component(&self.title),
        )
    }
}

/// Normalizes a string for cache keys using Unicode NFC + full `.to_lowercase()`.
#[must_use]
pub fn normalize_cache_component(input: &str) -> Box<str> {
    let nfc: String = input.trim().nfc().collect();
    let lower = nfc.to_lowercase();
    Box::from(MULTI_SPACE_RE.replace_all(&lower, " ").trim())
}

/// Normalizes query and candidate strings identically for Stage 2 fuzzy scoring:
/// Unicode NFD + combining-mark removal + `deunicode` transliteration +
/// lowercase + `&` -> `and` + punctuation stripping.
#[must_use]
pub fn normalize_for_match(input: &str) -> String {
    let nfd_no_marks: String = input
        .nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect();
    let ascii = deunicode(&nfd_no_marks);
    let lower = ascii.to_lowercase().replace('&', " and ");
    let mut cleaned = String::with_capacity(lower.len());
    let mut prev_space = true;
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            cleaned.push(ch);
            prev_space = false;
        } else if !prev_space {
            cleaned.push(' ');
            prev_space = true;
        }
    }
    cleaned.trim().to_string()
}

/// Strips search-polluting qualifiers (official video, remaster years, feat.)
/// from a candidate or query string.
#[must_use]
pub fn strip_search_noise(raw: &str) -> String {
    let mut current = LEADING_TRACK_NUM_RE.replace(raw.trim(), "").into_owned();
    loop {
        let after_feat = FEAT_BRACKET_RE.replace_all(&current, "").into_owned();
        let after_trailing = TRAILING_NOISE_RE.replace(&after_feat, "").into_owned();
        let after_unbracketed = UNBRACKETED_NOISE_RE
            .replace(&after_trailing, "")
            .into_owned();
        let trimmed = after_unbracketed.trim().to_string();
        if trimmed == current {
            break;
        }
        current = trimmed;
    }
    let final_str = FEAT_INLINE_RE.replace(&current, "").into_owned();
    MULTI_SPACE_RE
        .replace_all(final_str.trim(), " ")
        .trim()
        .to_string()
}

/// Sanitizes raw `(artist, title, album, station_name)` metadata into a
/// [`SanitizedTrackQuery`].
///
/// Returns `None` if the metadata represents a jingle, commercial, station ID,
/// placeholder, or lacks two valid fields.
#[must_use]
pub fn sanitize_track_query(
    raw_artist: Option<&str>,
    raw_title: Option<&str>,
    raw_album: Option<&str>,
    station_name: Option<&str>,
) -> Option<SanitizedTrackQuery> {
    let artist_opt = raw_artist.map(str::trim).filter(|s| !s.is_empty());
    let title_opt = raw_title.map(str::trim).filter(|s| !s.is_empty());

    let (parsed_artist, parsed_title, parsed_album_hint) = match (artist_opt, title_opt) {
        (Some(a), Some(t)) => strip_redundant_artist_prefix(a, t),
        (None, Some(t)) => split_combined_stream_title(t)?,
        _ => return None,
    };

    let combined_raw = format!("{parsed_artist} {parsed_title}");
    if NON_MUSIC_RE.is_match(&parsed_artist) || NON_MUSIC_RE.is_match(&parsed_title) {
        return None;
    }

    if matches_station_name(&parsed_artist, station_name)
        || matches_station_name(&parsed_title, station_name)
    {
        return None;
    }

    let variants = RequestedVariants::from_raw(&combined_raw);

    let clean_artist = strip_search_noise(&parsed_artist);
    let clean_title = strip_search_noise(&parsed_title);

    if is_placeholder_or_too_short(&clean_artist) || is_placeholder_or_too_short(&clean_title) {
        return None;
    }

    let album = raw_album
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(strip_search_noise)
        .filter(|s| !s.is_empty())
        .or(parsed_album_hint)
        .map(Box::<str>::from);

    Some(SanitizedTrackQuery {
        artist: Box::from(clean_artist),
        title: Box::from(clean_title),
        album,
        variants,
    })
}

fn strip_redundant_artist_prefix(artist: &str, title: &str) -> (String, String, Option<String>) {
    if let Some((left, right, album)) = split_combined_stream_title(title) {
        let norm_artist = normalize_for_match(artist);
        let norm_left = normalize_for_match(&left);
        if !norm_artist.is_empty()
            && !norm_left.is_empty()
            && (norm_artist == norm_left || jaro_winkler(&norm_artist, &norm_left) >= 0.90)
        {
            return (artist.to_string(), right, album);
        }
    }
    (artist.to_string(), title.to_string(), None)
}

fn split_combined_stream_title(raw: &str) -> Option<(String, String, Option<String>)> {
    if let Some(caps) = QUOTED_BY_RE.captures(raw) {
        let title = caps.get(1)?.as_str().trim().to_string();
        let artist = caps.get(2)?.as_str().trim().to_string();
        return Some((artist, title, None));
    }

    let normalized_dashes = raw.replace(['–', '—'], "-");
    let parts: Vec<&str> = normalized_dashes.split(" - ").collect();
    if parts.len() < 2 {
        return None;
    }
    let first = parts[0].trim().to_string();
    let second = parts[1].trim().to_string();
    if parts.len() == 2 {
        return Some((first, second, None));
    }
    let third = parts[2..].join(" - ");
    let third_trimmed = third.trim();
    if VERSION_TAG_RE.is_match(third_trimmed) {
        Some((first, second, None))
    } else {
        Some((first, second, Some(third_trimmed.to_string())))
    }
}

fn is_placeholder_or_too_short(s: &str) -> bool {
    let trimmed = s.trim();
    if PLACEHOLDER_RE.is_match(trimmed) {
        return true;
    }
    trimmed.chars().filter(|c| c.is_alphanumeric()).count() < 2
}

fn matches_station_name(field: &str, station_name: Option<&str>) -> bool {
    let Some(station) = station_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let norm_field = normalize_for_match(field);
    let norm_station = normalize_for_match(station);
    if norm_field.is_empty() || norm_station.is_empty() {
        return false;
    }
    norm_field == norm_station || jaro_winkler(&norm_field, &norm_station) >= 0.88
}
