//! Shared cover-art retrieval, station-logo discovery, image validation,
//! caching, and perceptual visual verification for MPD and Bluetooth.

pub(crate) mod cache;
pub(crate) mod config;
pub(crate) mod image_guard;
pub(crate) mod providers;
pub(crate) mod resilience;
pub(crate) mod sanitize;
pub(crate) mod scoring;
pub(crate) mod transport;
pub(crate) mod visual_verify;

use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use cache::{
    BT_UPGRADE_CACHE_CAPACITY, DEFAULT_TRACK_ART_CACHE_DIR, POSITIVE_MEMORY_TTL,
    STATION_CACHE_CAPACITY, TRACK_CACHE_CAPACITY, TrackArtDiskCache, TtlLruCache, content_sha256,
};
#[doc(inline)]
pub use cache::{DISK_TRACK_TTL_SECS, now_unix_secs};
#[doc(inline)]
pub use config::{
    CoverArtConfig, DEFAULT_BT_UPGRADE_THRESHOLD_PX, DEFAULT_BT_UPGRADE_TIMEOUT_MS,
    DEFAULT_NEGATIVE_CACHE_TTL_MINS, DEFAULT_USER_AGENT, MatchStrictness, SharedCoverArtConfig,
};
#[doc(inline)]
pub use image_guard::{
    ImageKind, ValidatedImage, is_valid_raster_content_type, validate_image_bytes,
};
use providers::deezer::search_deezer;
#[doc(inline)]
pub use providers::homepage_icon::fetch_homepage_icon;
use providers::itunes::search_itunes;
use providers::musicbrainz::search_musicbrainz;
#[doc(inline)]
pub use providers::radio_browser::{
    MirrorPool, StationLookupHit, clean_station_query, lookup_by_url, lookup_station_logo_by_name,
    normalize_stream_url, registrable_domain,
};
#[doc(inline)]
pub use resilience::{InflightDeduper, LookupOutcome, ProviderGuard, ProviderGuards};
#[doc(inline)]
pub use sanitize::{
    RequestedVariants, SanitizedTrackQuery, normalize_cache_component, normalize_for_match,
    sanitize_track_query, strip_search_noise,
};
#[doc(inline)]
pub use scoring::{
    CandidateReleaseType, ScoredCandidate, TrackCandidate, TrackProvider, score_candidates,
};
#[doc(inline)]
pub use transport::{
    BodyCap, HttpFetch, HttpResponse, LiveTransport, MockTransport, STATIC_RADIO_BROWSER_MIRRORS,
    Transport, fetch_validated_image,
};
/// Mirror-discovery DNS seam, exposed only under `test-util` so integration
/// tests can drive [`discover_mirrors_with_dns`] with a scripted fake.
#[cfg(feature = "test-util")]
#[doc(inline)]
pub use transport::{MirrorDns, RealDns, ScriptedDns, discover_mirrors_with_dns};
#[doc(inline)]
pub use visual_verify::{VisualVerifyMetrics, VisualVerifyOutcome, verify_cover_match};

const MAX_BT_PREVIEW_CANDIDATES: usize = 5;
const MIN_BT_UPGRADED_DIM: u32 = 400;

type TrackKey = (Box<str>, Box<str>);
type BtUpgradeKey = (Box<str>, Box<str>, [u8; 32]);

/// Shared multi-provider cover-art and station-logo resolver.
#[derive(Debug, Clone)]
pub struct CoverArtResolver {
    config: SharedCoverArtConfig,
    transport: Arc<dyn Transport>,
    guards: ProviderGuards,
    mirror_pool: Arc<MirrorPool>,
    track_cache: Arc<TtlLruCache<TrackKey, Vec<u8>>>,
    station_cache: Arc<TtlLruCache<Box<str>, Vec<u8>>>,
    bt_upgrade_cache: Arc<TtlLruCache<BtUpgradeKey, Vec<u8>>>,
    track_disk_cache: Arc<TrackArtDiskCache>,
    track_inflight: Arc<InflightDeduper<TrackKey, LookupOutcome<Vec<u8>>>>,
    station_inflight: Arc<InflightDeduper<Box<str>, LookupOutcome<Vec<u8>>>>,
}

impl CoverArtResolver {
    /// Creates a production [`CoverArtResolver`] using [`LiveTransport`] and the
    /// persistent on-disk track cache at `DEFAULT_TRACK_ART_CACHE_DIR`.
    #[must_use]
    pub fn new(config: SharedCoverArtConfig) -> Self {
        let disk_cache = TrackArtDiskCache::at(DEFAULT_TRACK_ART_CACHE_DIR).unwrap_or_else(|e| {
            tracing::warn!(
                error = %e,
                path = DEFAULT_TRACK_ART_CACHE_DIR,
                "Persistent track art cache unavailable; using in-memory only"
            );
            TrackArtDiskCache::disabled()
        });
        Self::with_parts(config, Arc::new(LiveTransport::new()), Arc::new(disk_cache))
    }

    /// Creates a mocked [`CoverArtResolver`] and its companion [`MockTransport`]
    /// with no disk side effects for hermetic testing.
    #[must_use]
    pub fn new_mocked(config: CoverArtConfig) -> (Self, MockTransport) {
        Self::new_mocked_shared(Arc::new(RwLock::new(config)))
    }

    /// Creates a mocked [`CoverArtResolver`] and its companion [`MockTransport`]
    /// backed by a caller-provided [`SharedCoverArtConfig`] so live config edits
    /// are observed identically to the hardware resolver.
    #[must_use]
    pub fn new_mocked_shared(config: SharedCoverArtConfig) -> (Self, MockTransport) {
        let mock = MockTransport::new();
        let resolver = Self::with_parts(
            config,
            Arc::new(mock.clone()),
            Arc::new(TrackArtDiskCache::disabled()),
        );
        (resolver, mock)
    }

    /// Creates a mocked [`CoverArtResolver`] backed by an explicit disk cache
    /// directory (for persistent disk cache tests).
    #[must_use]
    pub fn new_mocked_with_disk_cache(
        config: CoverArtConfig,
        disk_dir: &Path,
    ) -> (Self, MockTransport) {
        let mock = MockTransport::new();
        let disk_cache =
            TrackArtDiskCache::at(disk_dir).unwrap_or_else(|_| TrackArtDiskCache::disabled());
        let resolver = Self::with_parts(
            Arc::new(RwLock::new(config)),
            Arc::new(mock.clone()),
            Arc::new(disk_cache),
        );
        (resolver, mock)
    }

    fn with_parts(
        config: SharedCoverArtConfig,
        transport: Arc<dyn Transport>,
        track_disk_cache: Arc<TrackArtDiskCache>,
    ) -> Self {
        Self {
            config,
            transport,
            guards: ProviderGuards::default(),
            mirror_pool: Arc::new(MirrorPool::new()),
            track_cache: Arc::new(TtlLruCache::new(TRACK_CACHE_CAPACITY)),
            station_cache: Arc::new(TtlLruCache::new(STATION_CACHE_CAPACITY)),
            bt_upgrade_cache: Arc::new(TtlLruCache::new(BT_UPGRADE_CACHE_CAPACITY)),
            track_disk_cache,
            track_inflight: Arc::new(InflightDeduper::new()),
            station_inflight: Arc::new(InflightDeduper::new()),
        }
    }

    /// Returns a snapshot of the current [`CoverArtConfig`].
    #[must_use]
    pub fn config_snapshot(&self) -> CoverArtConfig {
        self.config
            .read()
            .unwrap_or_else(|e| {
                tracing::warn!("Recovered from poisoned CoverArtConfig read lock");
                e.into_inner()
            })
            .clone()
    }

    /// Replaces the live [`CoverArtConfig`] (used when settings are updated).
    pub fn update_config(&self, next: CoverArtConfig) {
        *self.config.write().unwrap_or_else(|e| {
            tracing::warn!("Recovered from poisoned CoverArtConfig write lock");
            e.into_inner()
        }) = next;
    }

    /// Fetches and validates a direct image URL (such as an ICY `StreamUrl` or
    /// HLS `WXXX` artwork link) through the Stage 4 raster gate.
    pub async fn fetch_and_validate_image(
        &self,
        url: &str,
        kind: ImageKind,
    ) -> LookupOutcome<Vec<u8>> {
        let transport = Arc::clone(&self.transport);
        let url_owned = url.to_string();
        let ua = self.config_snapshot().user_agent;
        spawn_lookup(move || {
            let (img, transient) =
                fetch_validated_image(transport.as_ref(), &url_owned, ua.as_ref(), kind, None);
            match img {
                Some(v) => LookupOutcome::Hit(v.bytes),
                None if transient => LookupOutcome::TransientError,
                None => LookupOutcome::NotFound,
            }
        })
        .await
    }

    /// Synchronous counterpart to [`Self::resolve_track_art`] for callers already
    /// executing on a `spawn_blocking` thread.
    #[must_use]
    pub fn resolve_track_art_sync(
        &self,
        raw_artist: Option<&str>,
        raw_title: Option<&str>,
        raw_album: Option<&str>,
        station_name: Option<&str>,
    ) -> LookupOutcome<Vec<u8>> {
        let (query, key, disk_key) =
            match self.prepare_track_lookup(raw_artist, raw_title, raw_album, station_name) {
                Ok(prepared) => prepared,
                Err(early) => return early,
            };
        let outcome = self.resolve_track_blocking(&query);
        self.commit_track_outcome(key, &disk_key, &outcome);
        outcome
    }

    /// Synchronous counterpart to [`Self::resolve_station_by_url`] for callers
    /// already executing on a `spawn_blocking` thread.
    #[must_use]
    pub fn resolve_station_by_url_sync(&self, stream_url: &str) -> LookupOutcome<StationLookupHit> {
        let cfg = self.config_snapshot();
        if !cfg.mpd_station_art_lookup {
            return LookupOutcome::NotFound;
        }
        lookup_by_url(
            self.transport.as_ref(),
            &self.mirror_pool,
            &self.guards.radio_browser,
            stream_url,
            cfg.user_agent.as_ref(),
            cfg.homepage_icon_fallback,
        )
    }

    /// Synchronous counterpart to [`Self::resolve_station_logo`] for callers
    /// already executing on a `spawn_blocking` thread.
    #[must_use]
    pub fn resolve_station_logo_sync(
        &self,
        station_name: &str,
        stream_url_hint: Option<&str>,
    ) -> LookupOutcome<Vec<u8>> {
        let cfg = self.config_snapshot();
        let (key, cleaned) = match self.prepare_station_logo_lookup(&cfg, station_name) {
            Ok(pair) => pair,
            Err(early) => return early,
        };
        let outcome = self.run_station_logo_blocking(&cfg, &cleaned, stream_url_hint);
        self.station_cache.put_outcome(
            key,
            &outcome,
            POSITIVE_MEMORY_TTL,
            cfg.negative_cache_ttl(),
        );
        outcome
    }

    /// Resolves verified track cover art using Stage 1 sanitization, Stage 2
    /// multi-provider cascade + local scoring, Stage 4 image validation, and
    /// singleflight + TTL caching.
    pub async fn resolve_track_art(
        &self,
        raw_artist: Option<&str>,
        raw_title: Option<&str>,
        raw_album: Option<&str>,
        station_name: Option<&str>,
    ) -> LookupOutcome<Vec<u8>> {
        let (query, key, disk_key) =
            match self.prepare_track_lookup(raw_artist, raw_title, raw_album, station_name) {
                Ok(prepared) => prepared,
                Err(early) => return early,
            };

        let this = self.clone();
        self.track_inflight
            .run(key.clone(), move || async move {
                let outcome = spawn_lookup(move || this.resolve_track_blocking(&query)).await;

                self.commit_track_outcome(key, &disk_key, &outcome);
                outcome
            })
            .await
    }

    fn prepare_track_lookup(
        &self,
        raw_artist: Option<&str>,
        raw_title: Option<&str>,
        raw_album: Option<&str>,
        station_name: Option<&str>,
    ) -> Result<(SanitizedTrackQuery, TrackKey, String), LookupOutcome<Vec<u8>>> {
        let Some(query) = sanitize_track_query(raw_artist, raw_title, raw_album, station_name)
        else {
            return Err(LookupOutcome::NotFound);
        };
        let key = query.cache_key();
        let disk_key = format!("{}::{}", key.0, key.1);
        if let Some(cached) = self.try_cached_track(&key, &disk_key) {
            return Err(cached);
        }
        Ok((query, key, disk_key))
    }

    fn try_cached_track(&self, key: &TrackKey, disk_key: &str) -> Option<LookupOutcome<Vec<u8>>> {
        if let Some(cached) = self.track_cache.get(key) {
            return Some(cached);
        }
        if let Some(bytes) = self.track_disk_cache.get(disk_key) {
            let outcome = LookupOutcome::Hit(bytes);
            let neg_ttl = self.config_snapshot().negative_cache_ttl();
            self.track_cache
                .put_outcome(key.clone(), &outcome, POSITIVE_MEMORY_TTL, neg_ttl);
            return Some(outcome);
        }
        None
    }

    fn commit_track_outcome(
        &self,
        key: TrackKey,
        disk_key: &str,
        outcome: &LookupOutcome<Vec<u8>>,
    ) {
        let neg_ttl = self.config_snapshot().negative_cache_ttl();
        self.track_cache
            .put_outcome(key, outcome, POSITIVE_MEMORY_TTL, neg_ttl);
        if let LookupOutcome::Hit(bytes) = outcome
            && let Err(err) = self.track_disk_cache.put(disk_key, bytes)
        {
            tracing::warn!(error = %err, key = %disk_key, "Failed to persist track art cache entry");
        }
    }

    /// Attempts a perceptually verified high-resolution web upgrade for a
    /// low-resolution Bluetooth BIP cover image.
    ///
    /// Returns `LookupOutcome::Hit(bytes)` only if:
    /// 1. `bt_bytes` decodes with `min(w, h) <= cfg.bt_upgrade_threshold_px`,
    /// 2. a Stage 2 candidate clears metadata scoring,
    /// 3. its lightweight preview thumbnail passes Stage 5 `verify_cover_match`, and
    /// 4. its full hi-res asset decodes with `min(w, h) >= 400` and exceeds `bt_bytes`.
    pub async fn resolve_bluetooth_hires_upgrade(
        &self,
        raw_artist: Option<&str>,
        raw_title: Option<&str>,
        raw_album: Option<&str>,
        bt_bytes: &[u8],
    ) -> LookupOutcome<Vec<u8>> {
        let cfg = self.config_snapshot();
        if !cfg.bluetooth_hires_upgrade {
            return LookupOutcome::NotFound;
        }
        let Some(query) = sanitize_track_query(raw_artist, raw_title, raw_album, None) else {
            return LookupOutcome::NotFound;
        };
        let bt_hash = content_sha256(bt_bytes);
        let (k_artist, k_title) = query.cache_key();
        let cache_key = (k_artist, k_title, bt_hash);

        if let Some(cached) = self.bt_upgrade_cache.get(&cache_key) {
            return cached;
        }

        let bt_owned = bt_bytes.to_vec();
        let this = self.clone();
        let outcome =
            spawn_lookup(move || this.resolve_bt_upgrade_blocking(&cfg, &query, &bt_owned)).await;

        let neg_ttl = self.config_snapshot().negative_cache_ttl();
        self.bt_upgrade_cache
            .put_outcome(cache_key, &outcome, POSITIVE_MEMORY_TTL, neg_ttl);
        outcome
    }

    /// Resolves a radio station's identity and validated `>= 64x64` logo by
    /// stream URL via Radio-Browser `byurl` (with mirror failover and homepage fallback).
    pub async fn resolve_station_by_url(
        &self,
        stream_url: &str,
    ) -> LookupOutcome<StationLookupHit> {
        let cfg = self.config_snapshot();
        if !cfg.mpd_station_art_lookup {
            return LookupOutcome::NotFound;
        }
        let this = self.clone();
        let url_owned = stream_url.to_string();
        spawn_lookup(move || {
            lookup_by_url(
                this.transport.as_ref(),
                &this.mirror_pool,
                &this.guards.radio_browser,
                &url_owned,
                cfg.user_agent.as_ref(),
                cfg.homepage_icon_fallback,
            )
        })
        .await
    }

    /// Resolves a validated `>= 64x64` radio station logo by station name via
    /// two-pass Radio-Browser search (`nameExact=true` -> similarity-gated fallback).
    pub async fn resolve_station_logo(
        &self,
        station_name: &str,
        stream_url_hint: Option<&str>,
    ) -> LookupOutcome<Vec<u8>> {
        let cfg = self.config_snapshot();
        let (key, cleaned) = match self.prepare_station_logo_lookup(&cfg, station_name) {
            Ok(pair) => pair,
            Err(early) => return early,
        };

        let this = self.clone();
        let hint_owned = stream_url_hint.map(Box::<str>::from);
        let neg_ttl = cfg.negative_cache_ttl();
        self.station_inflight
            .run(key.clone(), move || async move {
                let outcome = spawn_lookup(move || {
                    this.run_station_logo_blocking(&cfg, &cleaned, hint_owned.as_deref())
                })
                .await;

                self.station_cache
                    .put_outcome(key, &outcome, POSITIVE_MEMORY_TTL, neg_ttl);
                outcome
            })
            .await
    }

    fn prepare_station_logo_lookup(
        &self,
        cfg: &CoverArtConfig,
        station_name: &str,
    ) -> Result<(Box<str>, String), LookupOutcome<Vec<u8>>> {
        if !cfg.mpd_station_art_lookup {
            return Err(LookupOutcome::NotFound);
        }
        let cleaned = clean_station_query(station_name);
        if cleaned.is_empty() {
            return Err(LookupOutcome::NotFound);
        }
        let key = normalize_cache_component(&cleaned);
        if let Some(cached) = self.station_cache.get(&key) {
            return Err(cached);
        }
        Ok((key, cleaned))
    }

    fn run_station_logo_blocking(
        &self,
        cfg: &CoverArtConfig,
        cleaned: &str,
        stream_url_hint: Option<&str>,
    ) -> LookupOutcome<Vec<u8>> {
        lookup_station_logo_by_name(
            self.transport.as_ref(),
            &self.mirror_pool,
            &self.guards.radio_browser,
            cleaned,
            stream_url_hint,
            cfg.match_strictness,
            cfg.user_agent.as_ref(),
            cfg.homepage_icon_fallback,
        )
    }

    fn resolve_track_blocking(&self, query: &SanitizedTrackQuery) -> LookupOutcome<Vec<u8>> {
        let cfg = self.config_snapshot();
        let mut saw_transient = false;

        for provider in enabled_providers(&cfg) {
            let search_res = self.query_provider(provider, query, &cfg);
            let candidates = match search_res {
                LookupOutcome::Hit(list) => list,
                LookupOutcome::NotFound => continue,
                LookupOutcome::TransientError => {
                    saw_transient = true;
                    continue;
                }
            };

            let scored = score_candidates(query, candidates, cfg.match_strictness);
            for item in scored {
                if let Some(hires_img) =
                    self.fetch_candidate_hires_validated(&item, &cfg, &mut saw_transient, None)
                {
                    tracing::info!(
                        provider = ?item.candidate.provider,
                        artist = %query.artist,
                        title = %query.title,
                        width = hires_img.width,
                        height = hires_img.height,
                        "Track cover art fetched from web provider"
                    );
                    return LookupOutcome::Hit(hires_img.bytes);
                }
            }
        }

        if saw_transient {
            LookupOutcome::TransientError
        } else {
            LookupOutcome::NotFound
        }
    }

    fn resolve_bt_upgrade_blocking(
        &self,
        cfg: &CoverArtConfig,
        query: &SanitizedTrackQuery,
        bt_bytes: &[u8],
    ) -> LookupOutcome<Vec<u8>> {
        let Some(bt_img) = validate_image_bytes(bt_bytes.to_vec(), ImageKind::Preview) else {
            return LookupOutcome::NotFound;
        };
        let bt_min_dim = bt_img.width.min(bt_img.height);
        if bt_min_dim > cfg.bt_upgrade_threshold_px {
            return LookupOutcome::NotFound;
        }

        let started = Instant::now();
        let budget = cfg.bt_upgrade_timeout();
        let mut saw_transient = false;
        let mut previews_checked = 0_usize;

        for provider in enabled_providers(cfg) {
            if started.elapsed() >= budget || previews_checked >= MAX_BT_PREVIEW_CANDIDATES {
                break;
            }
            let candidates = match self.query_provider(provider, query, cfg) {
                LookupOutcome::Hit(list) => list,
                LookupOutcome::NotFound => continue,
                LookupOutcome::TransientError => {
                    saw_transient = true;
                    continue;
                }
            };
            let scored = score_candidates(query, candidates, cfg.match_strictness);
            for item in scored {
                if started.elapsed() >= budget || previews_checked >= MAX_BT_PREVIEW_CANDIDATES {
                    break;
                }
                previews_checked += 1;
                let remaining = budget.saturating_sub(started.elapsed());
                let (preview_opt, preview_transient) = fetch_validated_image(
                    self.transport.as_ref(),
                    item.candidate.preview_url.as_ref(),
                    cfg.user_agent.as_ref(),
                    ImageKind::Preview,
                    Some(remaining),
                );
                if preview_transient {
                    saw_transient = true;
                }
                let Some(preview) = preview_opt else {
                    continue;
                };

                match verify_cover_match(&bt_img.decoded, &preview.decoded) {
                    VisualVerifyOutcome::SkippedLowDetail { .. } => {
                        return LookupOutcome::NotFound;
                    }
                    VisualVerifyOutcome::Rejected(_) => {}
                    VisualVerifyOutcome::Accepted(_) => {
                        let hires_remaining = budget.saturating_sub(started.elapsed());
                        if !hires_remaining.is_zero()
                            && let Some(hires_img) = self.fetch_candidate_hires_validated(
                                &item,
                                cfg,
                                &mut saw_transient,
                                Some(hires_remaining),
                            )
                            && hires_img.width.min(hires_img.height) >= MIN_BT_UPGRADED_DIM
                            && hires_img.width.min(hires_img.height) > bt_min_dim
                            && matches!(
                                verify_cover_match(&bt_img.decoded, &hires_img.decoded),
                                VisualVerifyOutcome::Accepted(_)
                            )
                        {
                            tracing::info!(
                                provider = ?item.candidate.provider,
                                artist = %query.artist,
                                title = %query.title,
                                bt_width = bt_img.width,
                                bt_height = bt_img.height,
                                upgraded_width = hires_img.width,
                                upgraded_height = hires_img.height,
                                "Bluetooth cover art upgraded from web provider"
                            );
                            return LookupOutcome::Hit(hires_img.bytes);
                        }
                    }
                }
            }
        }

        if saw_transient {
            LookupOutcome::TransientError
        } else {
            LookupOutcome::NotFound
        }
    }

    fn query_provider(
        &self,
        provider: TrackProvider,
        query: &SanitizedTrackQuery,
        cfg: &CoverArtConfig,
    ) -> LookupOutcome<Vec<TrackCandidate>> {
        match provider {
            TrackProvider::Deezer => search_deezer(
                self.transport.as_ref(),
                &self.guards.deezer,
                query,
                cfg.user_agent.as_ref(),
            ),
            TrackProvider::Itunes => search_itunes(
                self.transport.as_ref(),
                &self.guards.itunes,
                query,
                cfg.user_agent.as_ref(),
            ),
            TrackProvider::MusicBrainz => search_musicbrainz(
                self.transport.as_ref(),
                &self.guards.musicbrainz,
                query,
                cfg.user_agent.as_ref(),
            ),
        }
    }

    fn fetch_candidate_hires_validated(
        &self,
        scored: &ScoredCandidate,
        cfg: &CoverArtConfig,
        saw_transient: &mut bool,
        timeout_override: Option<std::time::Duration>,
    ) -> Option<ValidatedImage> {
        let urls = std::iter::once(scored.candidate.hires_url.as_ref())
            .chain(scored.candidate.fallback_urls.iter().map(AsRef::as_ref));
        for url in urls {
            let (img, transient) = fetch_validated_image(
                self.transport.as_ref(),
                url,
                cfg.user_agent.as_ref(),
                ImageKind::TrackArt,
                timeout_override,
            );
            if transient {
                *saw_transient = true;
            }
            if let Some(valid) = img {
                return Some(valid);
            }
        }
        None
    }
}

fn enabled_providers(cfg: &CoverArtConfig) -> Vec<TrackProvider> {
    let mut out = Vec::with_capacity(3);
    if cfg.provider_deezer {
        out.push(TrackProvider::Deezer);
    }
    if cfg.provider_itunes {
        out.push(TrackProvider::Itunes);
    }
    if cfg.provider_musicbrainz {
        out.push(TrackProvider::MusicBrainz);
    }
    out
}

async fn spawn_lookup<T: Send + 'static>(
    f: impl FnOnce() -> LookupOutcome<T> + Send + 'static,
) -> LookupOutcome<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(res) => res,
        Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
        Err(_) => LookupOutcome::TransientError,
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CoverArtResolver>();
    assert_send_sync::<MockTransport>();
    assert_send_sync::<CoverArtConfig>();
    assert_send_sync::<TrackArtDiskCache>();
};
