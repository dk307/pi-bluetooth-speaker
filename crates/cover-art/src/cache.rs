//! Decoupled TTL-aware in-memory LRU caches and persistent on-disk track-art cache.
//!
//! Separates positive `Hit` entries (24 h in-memory TTL) from confirmed
//! `NotFound` entries (short TTL, default 30 min) and never stores
//! `TransientError`, eliminating cache poisoning.

use std::collections::VecDeque;
use std::fs;
use std::hash::Hash;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lru::LruCache;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::resilience::LookupOutcome;

/// Default on-disk directory for persistent track cover art.
pub const DEFAULT_TRACK_ART_CACHE_DIR: &str = "/var/cache/speaker-track-art";

/// Default capacity for the in-memory track artwork LRU cache.
pub const TRACK_CACHE_CAPACITY: NonZeroUsize = NonZeroUsize::new(256).unwrap();

/// Default capacity for the in-memory station logo LRU cache.
pub const STATION_CACHE_CAPACITY: NonZeroUsize = NonZeroUsize::new(128).unwrap();

/// Default capacity for the in-memory Bluetooth upgrade LRU cache.
pub const BT_UPGRADE_CACHE_CAPACITY: NonZeroUsize = NonZeroUsize::new(128).unwrap();

/// Default capacity for the persistent on-disk track artwork cache.
pub const DEFAULT_DISK_TRACK_CACHE_CAPACITY: NonZeroUsize = NonZeroUsize::new(512).unwrap();

/// Positive in-memory cache entry lifetime (24 hours).
pub const POSITIVE_MEMORY_TTL: Duration = Duration::from_hours(24);

/// Default on-disk track cache entry lifetime (30 days).
pub const DISK_TRACK_TTL_SECS: u64 = 30 * 24 * 60 * 60;

#[derive(Debug, Clone)]
enum CachedEntry<V> {
    Hit { value: V, expires_at: Instant },
    NotFound { expires_at: Instant },
}

/// TTL-aware LRU cache that stores `Hit` and `NotFound` separately and ignores
/// `TransientError`.
#[derive(Debug)]
pub struct TtlLruCache<K: Eq + Hash, V> {
    inner: Mutex<LruCache<K, CachedEntry<V>>>,
}

impl<K: Eq + Hash, V: Clone> TtlLruCache<K, V> {
    /// Creates a bounded TTL LRU cache with `capacity`.
    #[must_use]
    pub fn new(capacity: NonZeroUsize) -> Self {
        Self {
            inner: Mutex::new(LruCache::new(capacity)),
        }
    }

    /// Looks up `key`, returning `Some(LookupOutcome::Hit(v))` or
    /// `Some(LookupOutcome::NotFound)` if present and unexpired, or `None` on
    /// miss/expiration.
    pub fn get(&self, key: &K) -> Option<LookupOutcome<V>> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        let expired = match guard.get(key) {
            Some(CachedEntry::Hit { expires_at, .. } | CachedEntry::NotFound { expires_at }) => {
                now >= *expires_at
            }
            None => return None,
        };
        if expired {
            guard.pop(key);
            return None;
        }
        match guard.get(key) {
            Some(CachedEntry::Hit { value, .. }) => Some(LookupOutcome::Hit(value.clone())),
            Some(CachedEntry::NotFound { .. }) => Some(LookupOutcome::NotFound),
            None => None,
        }
    }

    /// Stores `outcome` under `key`. `TransientError` is a no-op so transient
    /// upstream faults never poison the cache.
    pub fn put_outcome(
        &self,
        key: K,
        outcome: &LookupOutcome<V>,
        positive_ttl: Duration,
        negative_ttl: Duration,
    ) {
        let now = Instant::now();
        let entry = match outcome {
            LookupOutcome::Hit(v) => CachedEntry::Hit {
                value: v.clone(),
                expires_at: now + positive_ttl,
            },
            LookupOutcome::NotFound => CachedEntry::NotFound {
                expires_at: now + negative_ttl,
            },
            LookupOutcome::TransientError => return,
        };
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .put(key, entry);
    }
}

/// Computes a 32-byte SHA-256 content digest for `bytes`.
#[must_use]
pub fn content_sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

/// Computes a hex-encoded SHA-256 string for filenames and cache keys.
#[must_use]
pub fn content_sha256_hex(bytes: &[u8]) -> String {
    let digest = content_sha256(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Returns current Unix timestamp in seconds.
#[must_use]
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TrackDiskRecord {
    key: Box<str>,
    art_file: Box<str>,
    fetched_at: u64,
}

/// Persistent FIFO-evicted on-disk cache for validated track cover art.
#[derive(Debug)]
pub struct TrackArtDiskCache {
    dir: Option<PathBuf>,
    capacity: NonZeroUsize,
    state: Mutex<VecDeque<TrackDiskRecord>>,
    write_lock: Mutex<()>,
}

impl TrackArtDiskCache {
    /// Opens or creates a disk cache at `dir` with default capacity (`512`).
    ///
    /// # Errors
    /// Returns [`io::Error`] if `dir` cannot be created or permissions fail.
    pub fn at(dir: impl AsRef<Path>) -> io::Result<Self> {
        Self::at_with_capacity(dir, DEFAULT_DISK_TRACK_CACHE_CAPACITY)
    }

    /// Opens or creates a disk cache at `dir` with explicit `capacity`.
    ///
    /// # Errors
    /// Returns [`io::Error`] if `dir` cannot be created or permissions fail.
    pub fn at_with_capacity(dir: impl AsRef<Path>, capacity: NonZeroUsize) -> io::Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        restrict_dir_permissions(&dir)?;
        let records = Self::load_index(&dir);
        Ok(Self {
            dir: Some(dir),
            capacity,
            state: Mutex::new(records),
            write_lock: Mutex::new(()),
        })
    }

    /// Process-local no-op disk cache when persistent storage is unavailable.
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            dir: None,
            capacity: DEFAULT_DISK_TRACK_CACHE_CAPACITY,
            state: Mutex::new(VecDeque::new()),
            write_lock: Mutex::new(()),
        }
    }

    /// Looks up `key` on disk, returning `None` if missing or expired past `DISK_TRACK_TTL_SECS`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        let dir = self.dir.as_ref()?;
        let now = now_unix_secs();
        let art_file = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let rec = guard.iter().find(|r| r.key.as_ref() == key)?;
            if now.saturating_sub(rec.fetched_at) > DISK_TRACK_TTL_SECS {
                return None;
            }
            rec.art_file.clone()
        };
        let path = dir.join(art_file.as_ref());
        let bytes = match fs::read(path) {
            Ok(b) if !b.is_empty() => b,
            Ok(_) => return None,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            Err(e) => {
                tracing::warn!(error = %e, file = %art_file, "Failed to read cached track art blob");
                return None;
            }
        };
        Some(bytes)
    }

    /// Persists validated `bytes` under `key` using atomic temp-file + rename.
    ///
    /// # Errors
    /// Returns [`io::Error`] if writing the blob or index fails.
    pub fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        let Some(dir) = self.dir.as_ref() else {
            return Ok(());
        };
        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key_hash = &content_sha256_hex(key.as_bytes())[..16];
        let body_hash = &content_sha256_hex(bytes)[..16];
        let filename: Box<str> = Box::from(format!("track-{key_hash}-{body_hash}.img"));
        let blob_path = dir.join(filename.as_ref());
        if !blob_path.exists() {
            let tmp_path = dir.join(format!("{filename}.tmp"));
            fs::write(&tmp_path, bytes)?;
            fs::rename(&tmp_path, &blob_path)?;
        }

        let mut next_state = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.clone()
        };
        let mut candidates = Vec::new();
        next_state.retain(|r| {
            if r.key.as_ref() == key {
                candidates.push(r.art_file.clone());
                false
            } else {
                true
            }
        });
        next_state.push_back(TrackDiskRecord {
            key: Box::from(key),
            art_file: filename.clone(),
            fetched_at: now_unix_secs(),
        });
        while next_state.len() > self.capacity.get() {
            if let Some(old) = next_state.pop_front() {
                candidates.push(old.art_file);
            }
        }
        let snapshot: Vec<TrackDiskRecord> = next_state.iter().cloned().collect();
        let stale_files: Vec<Box<str>> = candidates
            .into_iter()
            .filter(|f| !snapshot.iter().any(|r| r.art_file == *f))
            .collect();

        let index_tmp = dir.join("index.json.tmp");
        let index_path = dir.join("index.json");
        let json = serde_json::to_vec(&snapshot)?;
        fs::write(&index_tmp, json)?;
        fs::rename(index_tmp, index_path)?;

        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next_state;

        for old_file in stale_files {
            if let Err(err) = fs::remove_file(dir.join(old_file.as_ref())) {
                tracing::warn!(error = %err, file = %old_file, "Failed to remove evicted track art blob");
            }
        }
        Ok(())
    }

    fn load_index(dir: &Path) -> VecDeque<TrackDiskRecord> {
        let Ok(raw) = fs::read(dir.join("index.json")) else {
            return VecDeque::new();
        };
        serde_json::from_slice::<Vec<TrackDiskRecord>>(&raw)
            .map(VecDeque::from)
            .unwrap_or_default()
    }
}

#[cfg(unix)]
fn restrict_dir_permissions(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_dir_permissions(_dir: &Path) -> io::Result<()> {
    Ok(())
}
