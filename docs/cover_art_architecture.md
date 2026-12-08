# Cover Art Architecture (`speaker-cover-art` + `screen-manager`)

> **Status:** **Implemented** (#125, #126)

`crates/cover-art` (`speaker-cover-art`) provides unified cover-art retrieval, station-logo discovery, image validation, disk/memory caching, and perceptual visual verification across both **Bluetooth** and **MPD** sources.

---

## 1. Crate Structure (`crates/cover-art/src/`)

| Module | Responsibility |
| :--- | :--- |
| `lib.rs` | Public API surface (`CoverArtConfig`, `SharedCoverArtConfig`, provider entrypoints, cache/resilience/scoring re-exports) |
| `providers/` | Multi-provider lookup: `deezer.rs`, `itunes.rs`, `musicbrainz.rs`, `radio_browser.rs` (with `MirrorPool`), and `homepage_icon.rs` |
| `sanitize.rs` | Query normalization (`sanitize_track_query`, `strip_search_noise`, `normalize_for_match`) |
| `scoring.rs` | Candidate ranking (`TrackCandidate`, `ScoredCandidate`, `CandidateReleaseType`, `score_candidates`) |
| `image_guard.rs` | Content-type and raster image byte validation (`validate_image_bytes`, `ImageKind`, `ValidatedImage`) |
| `visual_verify.rs` | Perceptual cover-art comparison (`verify_cover_match`, `VisualVerifyMetrics`, `VisualVerifyOutcome`) |
| `cache.rs` | Bounded in-memory TTL/LRU caches (`TrackArtDiskCache`, `TtlLruCache`) and negative-cache TTL |
| `resilience.rs` | Request deduplication and circuit-breaking (`InflightDeduper`, `ProviderGuard`, `ProviderGuards`) |
| `transport.rs` | Mockable HTTP transport (`HttpFetch`, `Transport`, `LiveTransport`, `MockTransport`) |
| `config.rs` | Runtime settings (`CoverArtConfig`, `MatchStrictness`, Bluetooth upgrade threshold/timeout) |

---

## 2. Boundary with `speaker-mpd` (`crates/mpd`)

- **`crates/mpd`** owns MPD-specific stream/playlist parsing and station metadata (`stream_art.rs`, `station_cache.rs`, `station_resolve.rs`).
- **`crates/cover-art`** owns external provider queries (`iTunes`, `Deezer`, `MusicBrainz`, `RadioBrowser`, homepage icons), image validation, perceptual verification, and track-art caching.
- Bluetooth AVRCP/BIP cover art continues to arrive via `bt-manager` (`org.speaker.CoverArt1`), with optional high-resolution upgrade via `speaker-cover-art` when enabled.

---

## 3. Cover Art Settings UI (`services/screen-manager`)

- Exposed under **Settings → Cover Art Settings** (`services/screen-manager` #126).
- Persists `CoverArtConfig` options including match strictness (`MatchStrictness`), negative-cache TTL, and Bluetooth cover-art upgrade threshold/timeout.
