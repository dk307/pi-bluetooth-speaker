//! Stage 4: Full raster image validation gate.
//!
//! Rejects `image/svg+xml`, HTML error pages masquerading as `image/*`,
//! 1x1 tracking pixels, tiny icons, extreme banner aspect ratios, outliers
//! exceeding `10000x10000`, and truncated/corrupt image streams before any
//! payload enters a cache or UI.

use std::io::Cursor;

use image::{DynamicImage, ImageReader, Limits};

/// Maximum allowed pixel width or height (`10000` px) to reject decompression
/// bombs and extreme outliers while preserving high-resolution cover art.
pub const MAX_IMAGE_DIMENSION: u32 = 10_000;

/// Minimum and aspect-ratio policy for a fetched image category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    /// Full track cover art (`min(w, h) >= 100`, aspect `<= 2.0`).
    TrackArt,
    /// Radio station logo (`min(w, h) >= 64`, aspect `<= 2.5`).
    StationLogo,
    /// Lightweight preview thumbnail used for Stage 5 visual verification
    /// (`min(w, h) >= 32`, aspect `<= 2.5`).
    Preview,
}

impl ImageKind {
    const fn min_dimension(self) -> u32 {
        match self {
            Self::TrackArt => 100,
            Self::StationLogo => 64,
            Self::Preview => 32,
        }
    }

    const fn max_aspect_ratio(self) -> f64 {
        match self {
            Self::TrackArt => 2.0,
            Self::StationLogo | Self::Preview => 2.5,
        }
    }
}

/// Validated raster image with decoded dimensions and original encoded bytes.
#[derive(Debug, Clone)]
pub struct ValidatedImage {
    /// Original encoded image bytes (JPEG/PNG/WebP/etc.).
    pub bytes: Vec<u8>,
    /// Decoded pixel width.
    pub width: u32,
    /// Decoded pixel height.
    pub height: u32,
    /// Fully decoded raster image (available for visual verification without re-decoding).
    pub decoded: DynamicImage,
}

/// Checks whether an HTTP `Content-Type` header is an acceptable raster image MIME type.
///
/// Explicitly rejects `image/svg+xml` (which starts with `image/` but is not
/// supported by `image` crate raster decoders) as well as `text/html` / `application/json`.
#[must_use]
pub fn is_valid_raster_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let lower = ct.trim().to_ascii_lowercase();
    let media_type = lower.split(';').next().unwrap_or("").trim();
    media_type.starts_with("image/") && !media_type.contains("svg")
}

/// Validates raw image bytes by sniffing magic bytes, checking minimum
/// dimensions and aspect ratio for `kind`, and performing a full decode.
///
/// Returns `None` if the payload is empty, an HTML/SVG document, smaller than
/// `kind`'s minimum dimension, has an extreme banner aspect ratio, or fails
/// full pixel decoding.
#[must_use]
pub fn validate_image_bytes(bytes: Vec<u8>, kind: ImageKind) -> Option<ValidatedImage> {
    if bytes.is_empty() {
        return None;
    }

    let mut limits = Limits::no_limits();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    // Bound the decoded frame: 10k x 10k RGB alone is ~300 MB, which can
    // OOM the 1 GB Pi appliance on a hostile/oversized remote image.
    limits.max_alloc = Some(64 * 1024 * 1024);

    let mut dim_reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    dim_reader.limits(limits.clone());
    let (width, height) = dim_reader.into_dimensions().ok()?;

    let min_dim = width.min(height);
    let max_dim = width.max(height);
    if min_dim < kind.min_dimension() || min_dim == 0 || max_dim > MAX_IMAGE_DIMENSION {
        return None;
    }
    let aspect = f64::from(max_dim) / f64::from(min_dim);
    if aspect > kind.max_aspect_ratio() {
        return None;
    }

    let mut decode_reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    decode_reader.limits(limits);
    let decoded = decode_reader.decode().ok()?;

    Some(ValidatedImage {
        bytes,
        width,
        height,
        decoded,
    })
}
