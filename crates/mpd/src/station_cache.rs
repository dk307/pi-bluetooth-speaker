//! Persistent on-disk cache for resolved station identities and artwork.
//!
//! Playlist browsing resolves a station's human-readable name and logo once
//! (manifest → Radio-Browser → hostname waterfall) and stores the result here
//! so subsequent opens are instant and offline. Layout inside the cache
//! directory:
//!
//! * `index.json` — ordered JSON array of `{url, display_name, name_source,
//!   art_file}` records (oldest first; FIFO eviction past capacity).
//! * `art-<url-hash>-<content-hash>.img` — raw logo blob (content-addressed
//!   per URL so a re-put never overwrites the committed art).
//!
//! All writes are atomic (temp file + `rename`); a corrupt or missing index
//! degrades to an empty cache instead of failing (`M-PANIC-ON-BUG`).

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use speaker_cover_art::cache::{DISK_TRACK_TTL_SECS, now_unix_secs};

use crate::station_resolve::{StationIdentity, StationNameSource};

/// Default on-disk cache directory for resolved station identities.
pub const DEFAULT_STATION_CACHE_DIR: &str = "/var/cache/speaker-stations";

/// Default maximum number of cached station entries before FIFO eviction.
pub const DEFAULT_STATION_CACHE_CAPACITY: usize = 1024;

const INDEX_FILE: &str = "index.json";
const INDEX_TMP_FILE: &str = "index.json.tmp";
const BLOB_TMP_SUFFIX: &str = ".tmp";
const MAX_STATION_ART_BYTES: usize = 16 * 1024 * 1024;

/// Compile-time-proven non-zero cache capacity (see [`DEFAULT_STATION_CACHE_CAPACITY`]).
const CACHE_CAPACITY: NonZeroUsize = NonZeroUsize::new(DEFAULT_STATION_CACHE_CAPACITY)
    .expect("DEFAULT_STATION_CACHE_CAPACITY must be non-zero");

/// One cached station as persisted in `index.json` (art bytes live in the
/// referenced blob file, never inline in the index).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CacheRecord {
    /// Stream URL the entry was resolved for (cache key).
    url: Box<str>,
    /// Resolved human-readable station name.
    display_name: Box<str>,
    /// Waterfall tier that produced `display_name`.
    name_source: StationNameSource,
    /// Blob filename holding the logo bytes, if cached.
    art_file: Option<Box<str>>,
    /// Unix timestamp (seconds) when this record was written.
    #[serde(default)]
    fetched_at: u64,
}

/// Persistent station identity + artwork cache keyed by stream URL.
#[derive(Debug)]
pub struct StationCache {
    /// `None` for the process-local fallback used when the persistent cache
    /// directory cannot be opened: names still resolve, art is not persisted.
    dir: Option<PathBuf>,
    capacity: NonZeroUsize,
    state: Mutex<VecDeque<CacheRecord>>,
    /// Serializes writers so `put` can perform disk I/O without holding the
    /// state lock (and therefore without blocking concurrent `get` calls).
    write_lock: Mutex<()>,
}

/// Refuse a world-readable cache: station identities are the user's listening
/// history, so degraded mode is preferable to silently exposing it.
#[cfg(unix)]
fn restrict_cache_permissions(dir: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("cannot restrict station cache at {}: {e}", dir.display()),
        )
    })
}

#[cfg(not(unix))]
fn restrict_cache_permissions(_dir: &std::path::Path) -> io::Result<()> {
    Ok(())
}

impl StationCache {
    /// Opens (creating if needed) a cache at `dir` with the default capacity
    /// ([`DEFAULT_STATION_CACHE_CAPACITY`]).
    ///
    /// # Errors
    /// Returns an [`io::Error`] if the directory cannot be created.
    pub fn at(dir: impl AsRef<Path>) -> io::Result<Self> {
        Self::at_with_capacity(dir, CACHE_CAPACITY)
    }

    /// Opens (creating if needed) a cache at `dir` with an explicit entry
    /// `capacity` (parameterized so tests never shrink production constants).
    ///
    /// # Errors
    /// Returns an [`io::Error`] if the directory cannot be created.
    pub fn at_with_capacity(dir: impl AsRef<Path>, capacity: NonZeroUsize) -> io::Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        restrict_cache_permissions(&dir)?;
        let records = Self::load_index(&dir);
        Ok(Self {
            dir: Some(dir),
            capacity,
            state: Mutex::new(records),
            write_lock: Mutex::new(()),
        })
    }

    /// Creates a process-local, disk-free cache for when the persistent cache
    /// directory is unwritable. Human names still resolve and are cached for
    /// this process; artwork is resolved fresh on every browse.
    #[must_use]
    pub fn in_memory(capacity: NonZeroUsize) -> Self {
        Self {
            dir: None,
            capacity,
            state: Mutex::new(VecDeque::new()),
            write_lock: Mutex::new(()),
        }
    }

    /// Returns the cached [`StationIdentity`] for `url`, loading logo bytes
    /// from the blob file. A missing or unreadable blob degrades to
    /// `image_bytes: None` (the name is still served); a missing/corrupt index
    /// yields `None`.
    #[must_use]
    pub fn get(&self, url: &str) -> Option<StationIdentity> {
        // Clone the small index fields and release the lock before the blob
        // read: disk I/O must never serialize other cache users.
        let (display_name, art_file, name_source, fetched_at) = {
            let records = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let record = records.iter().find(|r| r.url.as_ref() == url)?;
            (
                record.display_name.clone(),
                record.art_file.clone(),
                record.name_source,
                record.fetched_at,
            )
        };
        let expired =
            fetched_at > 0 && now_unix_secs().saturating_sub(fetched_at) > DISK_TRACK_TTL_SECS;
        let image_bytes = if expired {
            None
        } else {
            art_file.as_deref().and_then(|file| self.read_blob(file))
        };
        Some(StationIdentity {
            display_name,
            image_bytes,
            name_source,
        })
    }

    /// Returns only the cached human name for `url` without touching art blobs.
    ///
    /// Row builders that display a label must not pay a 4 MiB `fs::read` whose
    /// bytes are immediately discarded; the thumbnail worker reads the blob
    /// when it actually needs it.
    #[must_use]
    pub fn get_name(&self, url: &str) -> Option<Box<str>> {
        let records = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        records
            .iter()
            .find(|r| r.url.as_ref() == url)
            .map(|r| r.display_name.clone())
    }

    /// Async counterpart to [`Self::get`] for callers on a Tokio runtime.
    ///
    /// The blob read is a `fs::read` of up to 4 MiB; running it on a
    /// current-thread runtime would stall the playlist command loop. The sync
    /// operation is moved to Tokio's blocking pool, while panics are re-raised
    /// and graceful cancellation degrades to a cache miss.
    #[must_use]
    pub async fn get_async(self: Arc<Self>, url: impl AsRef<str>) -> Option<StationIdentity> {
        let url: Box<str> = url.as_ref().into();
        match tokio::task::spawn_blocking(move || self.get(&url)).await {
            Ok(found) => found,
            Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
            Err(err) => {
                tracing::debug!(error = %err, "station cache get cancelled");
                None
            }
        }
    }

    /// Reads one art blob; a missing/unreadable blob degrades to `None`.
    fn read_blob(&self, file: &str) -> Option<Vec<u8>> {
        let dir = self.dir.as_ref()?;
        match fs::read(dir.join(file)) {
            Ok(bytes) if bytes.is_empty() => None,
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                tracing::warn!(error = %e, file = %file, "Failed to read cached station art blob");
                None
            }
        }
    }

    /// Stores `identity` (and its logo bytes, if any) under `url`, evicting
    /// the oldest entries past `capacity` and persisting `index.json`.
    ///
    /// Passing `image_bytes: None` (or empty/oversized bytes) **keeps** any
    /// previously cached blob — a transient art failure must never erase
    /// working art (failure keeps prior art).
    ///
    /// # Errors
    /// Returns an [`io::Error`] if the blob or index cannot be written; the
    /// in-memory index is only updated after the index write succeeds.
    /// Best-effort persistence: returns the underlying `io::Error` so callers
    /// can log it, but a failure must never fail the surrounding browse. See
    /// `M-BEST-EFFORT-PERSISTENCE` in `AGENTS.md`.
    pub fn put(&self, url: &str, identity: StationIdentity) -> io::Result<()> {
        // Serialize writers, but never hold the state mutex during disk I/O:
        // a 4 MiB logo write must not block concurrent `get` callers.
        let _writer = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let snapshot = {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        };
        let existing_art = snapshot
            .iter()
            .find(|r| r.url.as_ref() == url)
            .and_then(|r| r.art_file.clone());
        // A same-URL refresh writes a fresh content-addressed blob; the old
        // one must be removed only after the new index is durable.
        let superseded_art = existing_art.clone();
        let StationIdentity {
            display_name,
            image_bytes,
            name_source,
        } = identity;
        let art_file = match image_bytes {
            Some(bytes) if !bytes.is_empty() && bytes.len() <= MAX_STATION_ART_BYTES => {
                self.write_blob(url, &bytes)?.map(Box::<str>::from)
            }
            Some(bytes) if !bytes.is_empty() => {
                tracing::warn!(
                    url = %url,
                    bytes = bytes.len(),
                    "Station art exceeds cache limit; caching name only"
                );
                existing_art
            }
            // No (or empty) new art: keep any previously cached blob.
            _ => existing_art,
        };

        let committed_art = art_file.clone();
        let mut updated = snapshot;
        if let Some(pos) = updated.iter().position(|r| r.url.as_ref() == url) {
            updated.remove(pos);
        }
        updated.push_back(CacheRecord {
            url: Box::from(url),
            display_name,
            name_source,
            art_file,
            fetched_at: now_unix_secs(),
        });
        // Only delete blobs AFTER the new index is durable. Deleting first
        // would leave the old on-disk index pointing at removed blobs if the
        // index write fails, silently losing art on the next boot.
        let mut evicted_blobs: Vec<Box<str>> = Vec::new();
        if let Some(old) = superseded_art
            && Some(old.as_ref()) != committed_art.as_deref()
        {
            evicted_blobs.push(old);
        }
        while updated.len() > self.capacity.get() {
            let Some(evicted) = updated.pop_front() else {
                break;
            };
            tracing::debug!(url = %evicted.url, "Evicting station cache entry");
            if let Some(file) = evicted.art_file {
                evicted_blobs.push(file);
            }
        }
        self.write_index(&updated)?;
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = updated;
        if let Some(dir) = self.dir.as_ref() {
            for file in evicted_blobs {
                if let Err(e) = fs::remove_file(dir.join(file.as_ref()))
                    && e.kind() != io::ErrorKind::NotFound
                {
                    tracing::warn!(error = %e, file = %file, "Failed to delete evicted station art blob");
                }
            }
        }
        Ok(())
    }

    /// Async counterpart to [`Self::put`] for callers on a Tokio runtime.
    ///
    /// Blob and index writes are `fs::write`/`fs::rename` traffic that can
    /// stall a current-thread runtime for tens of milliseconds on Pi flash.
    /// The sync operation is moved to Tokio's blocking pool. Panics are
    /// re-raised; graceful cancellation becomes an `Interrupted` I/O error so
    /// the existing best-effort caller warning still fires.
    ///
    /// # Errors
    /// Returns the underlying [`io::Error`] from [`Self::put`], or
    /// `ErrorKind::Interrupted` if the blocking task was cancelled at shutdown.
    pub async fn put_async(
        self: Arc<Self>,
        url: impl AsRef<str>,
        identity: StationIdentity,
    ) -> io::Result<()> {
        let url: Box<str> = url.as_ref().into();
        match tokio::task::spawn_blocking(move || self.put(&url, identity)).await {
            Ok(result) => result,
            Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
            Err(err) => {
                tracing::debug!(error = %err, "station cache put cancelled");
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "station cache put cancelled during shutdown",
                ))
            }
        }
    }

    /// Loads `index.json`, degrading to an empty cache when missing/corrupt.
    fn load_index(dir: &Path) -> VecDeque<CacheRecord> {
        let path = dir.join(INDEX_FILE);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return VecDeque::new(),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    path = %path.display(),
                    "Failed to read station cache index; starting empty"
                );
                return VecDeque::new();
            }
        };
        match serde_json::from_slice::<Vec<CacheRecord>>(&bytes) {
            Ok(records) => records.into_iter().collect(),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    path = %path.display(),
                    "Corrupt station cache index; starting empty"
                );
                VecDeque::new()
            }
        }
    }

    /// Persists `records` atomically (temp file + rename).
    fn write_index(&self, records: &VecDeque<CacheRecord>) -> io::Result<()> {
        let Some(dir) = self.dir.as_ref() else {
            return Ok(());
        };
        let json = serde_json::to_vec(records)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = dir.join(INDEX_TMP_FILE);
        fs::write(&tmp, json)?;
        fs::rename(&tmp, dir.join(INDEX_FILE))?;
        Ok(())
    }

    /// Writes logo bytes to `art-<hash(url)>-<hash(bytes)>.img` atomically and
    /// returns the blob filename. The content hash makes a re-put write a new
    /// file instead of overwriting the one the committed index still points
    /// at, so a failed index write cannot destroy prior art. `None` in
    /// memory-only mode (names are cached, art is not persisted).
    fn write_blob(&self, url: &str, bytes: &[u8]) -> io::Result<Option<String>> {
        let Some(dir) = self.dir.as_ref() else {
            return Ok(None);
        };
        let file = format!(
            "art-{:016x}-{:016x}.img",
            fnv1a64(url.as_bytes()),
            fnv1a64(bytes)
        );
        let tmp = dir.join(format!("{file}{BLOB_TMP_SUFFIX}"));
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, dir.join(&file))?;
        Ok(Some(file))
    }
}

/// FNV-1a 64-bit hash — a tiny, dependency-free, deterministic blob name.
/// Birthday-bound collision probability for ≤1024 items in a 64-bit space is
/// about `1024^2 / 2^65` ≈ `2^-45` per put, and only ever affects art bytes —
/// names are keyed by URL in the index.
fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in data {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_01b3);
    }
    hash
}

/// Compile-time proof that [`StationCache`] is `Send + Sync`.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<StationCache>();
};
