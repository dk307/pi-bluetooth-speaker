//! High-resolution station logo extraction from a station's `homepage` HTML.
//!
//! Used when Radio-Browser's community-submitted `favicon` is missing, dead,
//! or smaller than 64x64. Priority order:
//! 1. Web App Manifest (`<link rel="manifest">`) PNG/WebP icons (512/192)
//! 2. Apple Touch Icons (`<link rel="apple-touch-icon">` or `/apple-touch-icon.png`)
//! 3. Standard raster `<link rel="icon">` (skipping SVG)
//! 4. Open Graph `<meta property="og:image">` (last resort)

use std::cmp::Reverse;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;

use crate::image_guard::{ImageKind, ValidatedImage};
use crate::transport::{BodyCap, HttpFetch, Transport, fetch_validated_image};

const HOMEPAGE_TIMEOUT: Duration = Duration::from_secs(4);

static LINK_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<link\b[^>]*>").expect("valid link tag regex"));
static META_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<meta\b[^>]*>").expect("valid meta tag regex"));
static ATTR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)\b([a-z0-9_:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#)
        .expect("valid attr regex")
});

#[derive(Debug, Deserialize)]
struct WebManifest {
    #[serde(default)]
    icons: Vec<WebManifestIcon>,
}

#[derive(Debug, Deserialize)]
struct WebManifestIcon {
    src: Option<String>,
    sizes: Option<String>,
    #[serde(rename = "type")]
    mime: Option<String>,
}

/// Attempts to fetch a validated `>= 64x64` station logo from `homepage_url`.
#[must_use]
pub fn fetch_homepage_icon(
    transport: &dyn Transport,
    homepage_url: &str,
    user_agent: &str,
) -> Option<ValidatedImage> {
    let trimmed = homepage_url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return None;
    }

    let HttpFetch::Response(resp) = transport.get(
        trimmed,
        &[],
        user_agent,
        Some(HOMEPAGE_TIMEOUT),
        BodyCap::Html,
    ) else {
        return None;
    };
    if resp.status != 200 || resp.body.is_empty() {
        return None;
    }
    let effective_base = resp.final_url.as_deref().unwrap_or(trimmed);
    let html = String::from_utf8_lossy(&resp.body);

    let mut manifest_urls = Vec::new();
    let mut apple_icons: Vec<(u32, String)> = Vec::new();
    let mut standard_icons: Vec<(u32, String)> = Vec::new();

    for m in LINK_TAG_RE.find_iter(&html) {
        let tag = m.as_str();
        let rel = extract_attr(tag, "rel").unwrap_or_default().to_lowercase();
        let href = match extract_attr(tag, "href") {
            Some(h) if !h.trim().is_empty() => h,
            _ => continue,
        };
        let mime = extract_attr(tag, "type").unwrap_or_default().to_lowercase();
        if mime.contains("svg") || is_svg_url(&href) {
            continue;
        }
        let resolved = resolve_url(effective_base, &href);
        let size = parse_max_size(extract_attr(tag, "sizes").as_deref());

        if has_rel_token(&rel, "manifest") {
            manifest_urls.push(resolved);
        } else if has_rel_token(&rel, "apple-touch-icon")
            || has_rel_token(&rel, "apple-touch-icon-precomposed")
        {
            apple_icons.push((size, resolved));
        } else if has_rel_token(&rel, "icon") || rel == "shortcut icon" {
            standard_icons.push((size, resolved));
        }
    }

    // 1. Web App Manifest icons
    for manifest_url in manifest_urls {
        if let Some(img) = try_manifest_icons(transport, &manifest_url, user_agent) {
            return Some(img);
        }
    }

    // 2. Apple Touch Icons (largest declared first; fallback to /apple-touch-icon.png)
    apple_icons.sort_by_key(|item| Reverse(item.0));
    if apple_icons.is_empty()
        && let Some(origin) = origin_of(effective_base)
    {
        apple_icons.push((0, format!("{origin}/apple-touch-icon.png")));
    }
    for (_, icon_url) in apple_icons {
        if let (Some(img), _) = fetch_validated_image(
            transport,
            &icon_url,
            user_agent,
            ImageKind::StationLogo,
            Some(HOMEPAGE_TIMEOUT),
        ) {
            return Some(img);
        }
    }

    // 3. Standard raster <link rel="icon">
    standard_icons.sort_by_key(|item| Reverse(item.0));
    for (_, icon_url) in standard_icons {
        if let (Some(img), _) = fetch_validated_image(
            transport,
            &icon_url,
            user_agent,
            ImageKind::StationLogo,
            Some(HOMEPAGE_TIMEOUT),
        ) {
            return Some(img);
        }
    }

    // 4. Open Graph <meta property="og:image" content="...">
    try_og_image(transport, &html, effective_base, user_agent)
}

fn try_og_image(
    transport: &dyn Transport,
    html: &str,
    effective_base: &str,
    user_agent: &str,
) -> Option<ValidatedImage> {
    for m in META_TAG_RE.find_iter(html) {
        let tag = m.as_str();
        let prop = extract_attr(tag, "property")
            .or_else(|| extract_attr(tag, "name"))
            .unwrap_or_default()
            .to_lowercase();
        if prop == "og:image"
            && let Some(content) = extract_attr(tag, "content")
            && !is_svg_url(&content)
        {
            let resolved = resolve_url(effective_base, &content);
            if let (Some(img), _) = fetch_validated_image(
                transport,
                &resolved,
                user_agent,
                ImageKind::StationLogo,
                Some(HOMEPAGE_TIMEOUT),
            ) {
                return Some(img);
            }
        }
    }

    None
}

fn try_manifest_icons(
    transport: &dyn Transport,
    manifest_url: &str,
    user_agent: &str,
) -> Option<ValidatedImage> {
    let HttpFetch::Response(resp) = transport.get(
        manifest_url,
        &[],
        user_agent,
        Some(HOMEPAGE_TIMEOUT),
        BodyCap::Json,
    ) else {
        return None;
    };
    if resp.status != 200 {
        return None;
    }
    let manifest: WebManifest = serde_json::from_slice(&resp.body).ok()?;
    let mut candidates: Vec<(u32, String)> = manifest
        .icons
        .into_iter()
        .filter_map(|icon| {
            let src = icon.src?.trim().to_string();
            if src.is_empty() || is_svg_url(&src) {
                return None;
            }
            if let Some(mime) = icon.mime
                && mime.to_ascii_lowercase().contains("svg")
            {
                return None;
            }
            let size = parse_max_size(icon.sizes.as_deref());
            Some((size, resolve_url(manifest_url, &src)))
        })
        .collect();

    // Prefer 512 / 192 / largest
    candidates.sort_by_key(|item| Reverse(item.0));
    for (_, url) in candidates {
        if let (Some(img), _) = fetch_validated_image(
            transport,
            &url,
            user_agent,
            ImageKind::StationLogo,
            Some(HOMEPAGE_TIMEOUT),
        ) {
            return Some(img);
        }
    }
    None
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    for caps in ATTR_RE.captures_iter(tag) {
        let key = caps.get(1)?.as_str();
        if key.eq_ignore_ascii_case(name) {
            let val = caps
                .get(2)
                .or_else(|| caps.get(3))
                .or_else(|| caps.get(4))?
                .as_str();
            return Some(val.trim().to_string());
        }
    }
    None
}

fn has_rel_token(rel: &str, token: &str) -> bool {
    rel.split_whitespace().any(|t| t == token)
}

fn is_svg_url(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.to_ascii_lowercase().ends_with(".svg")
}

fn parse_max_size(sizes: Option<&str>) -> u32 {
    let Some(s) = sizes else {
        return 0;
    };
    s.split_whitespace()
        .filter_map(|token| {
            let (w, h) = token.split_once(['x', 'X'])?;
            let wv: u32 = w.parse().ok()?;
            let hv: u32 = h.parse().ok()?;
            Some(wv.min(hv))
        })
        .max()
        .unwrap_or(0)
}

fn origin_of(url: &str) -> Option<&str> {
    let scheme_end = url.find("://")?;
    let rest = &url[scheme_end + 3..];
    let end = rest.find('/').map_or(url.len(), |idx| scheme_end + 3 + idx);
    Some(&url[..end])
}

/// Resolves relative or root-relative icon URLs against `base_url`.
#[must_use]
pub fn resolve_url(base_url: &str, reference: &str) -> String {
    let trimmed = reference.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }
    if trimmed.starts_with("//")
        && let Some(scheme_end) = base_url.find("://")
    {
        return format!("{}:{trimmed}", &base_url[..scheme_end]);
    }
    if let Some(origin) = origin_of(base_url) {
        if trimmed.starts_with('/') {
            return format!("{origin}{trimmed}");
        }
        let path_part = base_url.split(['?', '#']).next().unwrap_or(base_url);
        if let Some(last_slash) = path_part.rfind('/')
            && last_slash >= origin.len()
        {
            return format!("{}{trimmed}", &path_part[..=last_slash]);
        }
        return format!("{origin}/{trimmed}");
    }
    trimmed.to_string()
}
