//! Configuration types and live-reload handle for `speaker-cover-art`.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Default HTTP `User-Agent` with contactable project URL (required by `MusicBrainz`
/// and recommended by `Radio-Browser`).
pub const DEFAULT_USER_AGENT: &str = concat!(
    "pi-bluetooth-speaker/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/dk307/pi-bluetooth-speaker)"
);

/// Default minimum Bluetooth image dimension below which hi-res web upgrade runs.
pub const DEFAULT_BT_UPGRADE_THRESHOLD_PX: u32 = 250;

/// Default time budget for background Bluetooth hi-res upgrade lookups.
pub const DEFAULT_BT_UPGRADE_TIMEOUT_MS: u32 = 4_000;

/// Default TTL in minutes for confirmed `NotFound` negative cache entries.
pub const DEFAULT_NEGATIVE_CACHE_TTL_MINS: u32 = 30;

/// Matching strictness preset controlling candidate similarity and score floors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MatchStrictness {
    /// Lower similarity thresholds; accepts more marginal matches.
    Relaxed,
    /// Recommended default thresholds balancing recall and false-positive rejection.
    #[default]
    Balanced,
    /// High similarity thresholds; prefers falling back to station art on doubt.
    Strict,
}

impl MatchStrictness {
    /// Minimum Jaro-Winkler similarity required on **both** `artist` and `title`
    /// in normal `(artist, title)` orientation.
    #[must_use]
    pub const fn normal_min_sim(self) -> f64 {
        match self {
            Self::Relaxed => 0.65,
            Self::Balanced => 0.72,
            Self::Strict => 0.80,
        }
    }

    /// Minimum Jaro-Winkler similarity required on **both** `artist` and `title`
    /// in swapped `(title, artist)` orientation.
    #[must_use]
    pub const fn swapped_min_sim(self) -> f64 {
        match self {
            Self::Relaxed => 0.78,
            Self::Balanced => 0.85,
            Self::Strict => 0.90,
        }
    }

    /// Minimum total candidate score required to accept a track artwork match.
    #[must_use]
    pub const fn min_accept_score(self) -> f64 {
        match self {
            Self::Relaxed => 35.0,
            Self::Balanced => 45.0,
            Self::Strict => 58.0,
        }
    }

    /// Minimum Jaro-Winkler similarity required for partial Radio-Browser
    /// station name search candidates.
    #[must_use]
    pub const fn station_min_sim(self) -> f64 {
        match self {
            Self::Relaxed => 0.72,
            Self::Balanced => 0.80,
            Self::Strict => 0.88,
        }
    }

    /// Human-readable label for UI selector rows.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Relaxed => "Relaxed",
            Self::Balanced => "Balanced",
            Self::Strict => "Strict",
        }
    }

    /// Steps cyclically through `Relaxed -> Balanced -> Strict` (`dir >= 0` advances,
    /// `dir < 0` goes back).
    #[must_use]
    pub const fn step(self, dir: i32) -> Self {
        match (self, dir < 0) {
            (Self::Relaxed, false) | (Self::Strict, true) => Self::Balanced,
            (Self::Balanced, false) | (Self::Relaxed, true) => Self::Strict,
            (Self::Strict, false) | (Self::Balanced, true) => Self::Relaxed,
        }
    }
}

/// Runtime configuration for cover-art and station-logo resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent provider and feature toggles"
)]
pub struct CoverArtConfig {
    /// Enable external track artwork lookup for MPD radio streams.
    pub mpd_track_art_lookup: bool,
    /// Enable Radio-Browser station logo lookup for MPD streams and playlists.
    pub mpd_station_art_lookup: bool,
    /// Enable perceptually verified hi-res web upgrades for low-res Bluetooth BIP art.
    pub bluetooth_hires_upgrade: bool,
    /// Enable web cover-art fallback when Bluetooth provides metadata without BIP art.
    pub bluetooth_web_art_lookup: bool,
    /// Candidate scoring strictness preset.
    pub match_strictness: MatchStrictness,
    /// Enable Deezer Public Search API (Primary track provider).
    pub provider_deezer: bool,
    /// Enable iTunes Search API (Secondary track provider).
    pub provider_itunes: bool,
    /// Enable `MusicBrainz` WS/2 + Cover Art Archive (Tertiary track provider).
    pub provider_musicbrainz: bool,
    /// Enable station homepage icon extraction (`manifest` / `apple-touch-icon` / `og:image`).
    pub homepage_icon_fallback: bool,
    /// Trigger Bluetooth hi-res upgrade when `min(width, height) <= threshold`.
    pub bt_upgrade_threshold_px: u32,
    /// Total time budget for background Bluetooth hi-res upgrade lookups.
    pub bt_upgrade_timeout_ms: u32,
    /// TTL in minutes for confirmed `NotFound` negative cache entries.
    pub negative_cache_ttl_mins: u32,
    /// Contactable HTTP `User-Agent` sent to external APIs.
    pub user_agent: Box<str>,
}

impl Default for CoverArtConfig {
    fn default() -> Self {
        Self {
            mpd_track_art_lookup: true,
            mpd_station_art_lookup: true,
            bluetooth_hires_upgrade: true,
            bluetooth_web_art_lookup: true,
            match_strictness: MatchStrictness::Balanced,
            provider_deezer: true,
            provider_itunes: true,
            provider_musicbrainz: true,
            homepage_icon_fallback: true,
            bt_upgrade_threshold_px: DEFAULT_BT_UPGRADE_THRESHOLD_PX,
            bt_upgrade_timeout_ms: DEFAULT_BT_UPGRADE_TIMEOUT_MS,
            negative_cache_ttl_mins: DEFAULT_NEGATIVE_CACHE_TTL_MINS,
            user_agent: Box::from(DEFAULT_USER_AGENT),
        }
    }
}

impl CoverArtConfig {
    /// Returns the confirmed-miss negative cache TTL as a [`Duration`].
    #[must_use]
    pub fn negative_cache_ttl(&self) -> Duration {
        Duration::from_secs(u64::from(self.negative_cache_ttl_mins.max(1)) * 60)
    }

    /// Returns the Bluetooth hi-res upgrade timeout budget as a [`Duration`].
    #[must_use]
    pub fn bt_upgrade_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.bt_upgrade_timeout_ms.max(250)))
    }
}

/// Thread-safe, live-reloadable configuration handle shared across MPD and Bluetooth.
pub type SharedCoverArtConfig = Arc<RwLock<CoverArtConfig>>;
