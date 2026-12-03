# MPD Playlist Browser Plan (Now Playing → Browse & Play)

> **Status:** **Plan only** (worktree `feat/mpd-playlist-browser`, based on `origin/main` @ `5d01172`).
>
> **Scope:** Give the Now Playing screen a dedicated (radio-icon) button that opens a two-level browser — *playlists → stations* — where every MPD saved playlist can be inspected and any station inside it played. Station rows show **human-readable names** (never raw URLs) and **cached cover-art thumbnails**. All domain logic lives in `crates/mpd` (`speaker-mpd`); `screen-manager` only hosts the worker wiring and the Slint UI.

---

## 1. Requirements & Locked Decisions

| # | Requirement | Decision |
|---|---|---|
| R1 | Browse MPD saved playlists from the UI | New full-screen overlay `PlaylistBrowserScreen`, opened from a new Now Playing button |
| R2 | Button on the Now Playing screen, radio icon | Third `OutlineIconButton` chained left of `visualizer_btn`; icon `assets/icons/radio.svg` (from `C:\Users\Deepak\Downloads\radio-svgrepo-com.svg`, available at `/mnt/c/Users/Deepak/Downloads/radio-svgrepo-com.svg`) |
| R3 | Human-readable names, never URLs | Name waterfall (§4): EXTINF title → `stations.toml` rule → Radio-Browser by-URL → `icy-name` header → hostname fallback |
| R4 | Station cover art + **cache it** | Reuse the #113 `StreamArtResolver` waterfall + new **persistent disk cache** in `speaker-mpd` (§5) |
| R5 | Logic in the `mpd` crate | All protocol, domain types, resolution, and caching live in `crates/mpd`; screen-manager gets worker + UI only |
| — | **Base branch** | `origin/main` (reuses #112 Now Playing abstraction + #113 stream-art waterfall; user confirmed) |
| — | **UX** | **Two-level browse:** playlists → tap playlist → stations list → tap station plays at that station (user confirmed) |
| — | **Row thumbnails** | Yes — each station row shows its cached logo (user confirmed) |

Non-goals: playlist create/save/delete/edit, library browsing (MPD runs `database=false` — see `docs/mpd_plan.md:54`, so `lsinfo`/`find`/`search` are unavailable by design; saved-playlist commands all work), shairport/AirPlay sources.

---

## 2. Current State (what we build on)

* **Device playlists** (`root@192.168.2.121`, read-only inspection): `/var/lib/mpd/playlists/{bollywood.m3u, stream_art_test.m3u}` — M3U with `#EXTINF:-1,<Station Name>` + stream URL lines. MPD v0.25, `bind 0.0.0.0:6600`, `playlist_directory` configured.
* **`crates/mpd` (`speaker-mpd`)**: async `MpdDevice` (TCP backend via `mpd_client =1.4.1` + `new_mocked()` controller), `MpdError` canonical errors, idle-event stream. Main adds `stream_art.rs` (feature `stream-art`): `StreamArtResolver::resolve_for_track()` waterfall (MPD native → ICY/HLS probe → track lookup → `stations.toml` manifest → Radio-Browser favicon → default), `StationManifest` (234 rules, `name_match`/`url_match`/`logo`), LRU in-memory caches, `StreamArtResolverMock`. **No playlist commands exist yet.**
* **`mpd_client 1.4.1` already provides every needed command** (vendored source verified): `GetPlaylists` (`listplaylists` → `Vec<Playlist{name, last_modified}>`), `GetPlaylist(name)` (`listplaylistinfo` → `Vec<Song>` with `title()` from EXTINF + `file` + `duration`), `LoadPlaylist::name()`, `ClearQueue` (`clear`), `Play::song(Song::Position(n))` (`play <pos>`).
* **`services/screen-manager` (main)**: depends on `speaker-mpd` with `features = ["stream-art"]` (`Cargo.toml:19`); `src/ui/sources_worker.rs` runs the `mpd-monitor` worker (std thread + current-thread tokio runtime, own `MpdDevice` + `StreamArtResolver`, `MpdCommandQueue` transport commands, cover-art `ArtTracker` with generation/cancellation guard); `ui/source_switcher.slint` + `ui/now_playing.slint` (#112) drive Now Playing; `ui/bluetooth_devices.slint` is the canonical full-screen scrollable-list overlay to copy.
* **Auto source switch**: audio-manager's `run_mpd_play_watcher` reports MPD play intent on `player` idle events → arbiter switches to `rmpd` (no extra work; verify on Pi).

---

## 3. Architecture

```
NowPlayingView                     PlaylistBrowserScreen (new .slint)
  [radio btn] ── callback ──▶ MainWindow.playlist_browser_open
                                     │  in models: [PlaylistRow], [StationRow{…, art:image}]
                                     ▼ (render thread, 50 ms sync timer drains)
                       Arc<Mutex<PlaylistSharedUpdate>>   ←── worker publishes
                                     ▲
                       playlist-worker (new std thread + current-thread rt)
                         ├─ MpdDevice::list_playlists / list_playlist / play_playlist_at
                         ├─ StationIdentityResolver (name waterfall)  ──┐
                         └─ StreamArtResolver (art waterfall)          │ speaker-mpd
                                                                       ▼
                                            StationCache (persistent disk, /var/cache/speaker-stations)
```

Rules honored: **no MPD TCP / HTTP on the render thread** (`M-NO-DBUS-ON-RENDER-THREAD`, screen-manager AGENTS §113) — everything runs on the dedicated worker; the render thread only drains shared state and updates models. Stale results dropped via generation counter (mirrors `ArtTracker`).

---

## 4. `crates/mpd` — Playlist Domain & Protocol (module `src/playlist.rs`, always-on feature)

**Domain types** (strong types, `Box<str>`, serde where crossing process boundaries):

```rust
pub struct PlaylistName(Box<str>);        // validated: non-empty, no control chars, no '/'
pub struct PlaylistSummary {
    name: PlaylistName,
    display_name: Box<str>,               // "bollywood.m3u" → "Bollywood" (strip .m3u/.m3u8,
                                           // separators → spaces, capitalize; see 4.1)
    last_modified: Option<Box<str>>,       // raw MPD timestamp (display-only subtitle)
}
pub struct PlaylistEntry {
    title: Option<Box<str>>,              // EXTINF title, if present
    uri: Box<str>,                        // stream URL (never rendered verbatim if title resolves)
    duration: Option<Duration>,           // None for live streams (EXTINF -1)
    index: u32,                           // queue position after `load` = play target
}
pub enum PlaylistLoadMode { Replace, Append }
```

**New `MpdDevice` methods** (same `exec` pipeline / retry / mock discipline as existing methods):

```rust
pub async fn list_playlists(&self) -> Result<Vec<PlaylistSummary>, MpdError>;      // GetPlaylists
pub async fn list_playlist(&self, name: &PlaylistName) -> Result<Vec<PlaylistEntry>, MpdError>; // GetPlaylist
pub async fn play_playlist_at(&self, name: &PlaylistName, index: u32,
                             mode: PlaylistLoadMode) -> Result<(), MpdError>;
    // Replace: ClearQueue → LoadPlaylist → Play::song(Song::Position(index))
    // Append:  LoadPlaylist → Play::song(Song::Position(queue_len + index)) — v1 ships Replace only,
    //          Append kept as enum for future UI affordance (or dropped if unused — anti-bloat check
    //          at implementation time; prefer shipping only Replace if Append has no caller).
```

**4.1 Display-name helper** (pure, unit-testable): `PlaylistSummary::display_name()` derivation — strip trailing `.m3u`/`.m3u8`, replace `_`/`-` runs with a single space, trim, uppercase first grapheme, lowercase rest **only when the name is all-lowercase/underscore style** (avoid mangling mixed-case names like `stream_art_test` → `Stream Art Test`).

**Mock extensions** (`MpdDeviceMock`, all setters/inspection on the controller per `M-MOCKABLE-SYSCALLS`):

```rust
MpdMockCommand::ListPlaylists | ListPlaylist(Box<str>) | PlayPlaylistAt { name: Box<str>, index: u32 }
mock.set_playlists(Vec<PlaylistSummary>);
mock.set_playlist_entries(name, Vec<PlaylistEntry>);   // symmetric failure when absent (M-MOCKABLE note:
                                                       // mock returns empty/NotFound exactly like real MPD)
```

Fault injection (`inject_fault`) applies unchanged; `MpdError` needs **no new variants**.

**Logging** (§4.6): `debug!` per successful list; `info!` on `play_playlist_at` (lifecycle: `playlist`, `index`, `mode`); `warn!` on command failures.

---

## 5. `crates/mpd` — Station Identity + Art Resolution + Persistent Cache (feature `stream-art`)

New module `src/station_resolve.rs` (or folded into `stream_art.rs` if smaller — decide at implementation; prefer separate module for reviewability).

**5.1 Name waterfall — `StationIdentity` for a bare URL:**

```rust
pub struct StationIdentity {
    pub display_name: Option<Box<str>>,
    pub image_bytes: Option<Vec<u8>>,   // raw logo, if resolved in the same pass
    pub name_source: Option<StationNameSource>,  // Manifest | RadioBrowser | IcyName | FallbackHost
}
pub async fn resolve_station_identity(&self, url: &str) -> StationIdentity;
```

Tiers (stop at first hit for the **name**; art may still resolve from a later tier):
1. **EXTINF title** — handled by caller before invoking this (it never reaches the resolver).
2. **`StationManifest` url match** — add `StationManifest::station_name_for_url(&self, url) -> Option<Box<str>>` returning the matching rule's `name_match` (already human names, e.g. `"Radio Paradise"`; see plan doc §5 config) when `url_match` matches. Cheap, offline.
3. **Radio-Browser by URL** — new `fetch_radio_browser_by_url(agent, url)`: `GET https://de1.api.radio-browser.info/json/stations/byurl/<url-encoded>` → `{ name, favicon }`; favicon fetched with the existing size/content-type guards (`fetch_cached_image` pattern). **One call yields both name and logo.** Pure JSON-parsing helpers extracted for fixture tests.
4. **`icy-name` response header** — extend `probe_live_stream` (or add a header-only variant) to capture `icy-name` alongside the already-captured `icy-logo`/`Content-Type`.
5. **Hostname fallback** — `StationNameSource::FallbackHost` → `url.host` (e.g. `stream.zeno.fm`), so the UI never shows a raw URL.

**5.2 Art** — reuse `StreamArtResolver::resolve_for_track()` with a synthetic `MpdTrack { file: url, title: None, artist: None, album: None, duration: None, station_name: resolved_name }` so the *existing* manifest → Radio-Browser(name-keyed) → default tiers apply unchanged. (Tier-1 MPD native and tier-2 stream probe skipped/fast-failed as today — for browse-time thumbnails prefer tiers 4–5 + disk cache; skip tier-2 probing at browse time to avoid opening N+1 connections: add a `resolve_art_for_url(url, station_name)` fast path that walks manifest → radio-browser → cache only.)

**5.3 Persistent cache — `StationCache` (the "and cache it" requirement):**

* Dir: `/var/cache/speaker-stations/` (root 0700, created like BT's `COVER_ART_CACHE_DIR`), **constructor-parameterized** (`StationCache::at(dir)`) — never `cfg(test)` path constants (§5.3 unconditional-constants rule).
* Layout: `index.json` (`serde_json`, already optional-dep of `stream-art`) mapping `url → { name, name_source, art_file }` + blob files `art-<fnv1a64(url)>.img`. FNV-1a 64 (tiny deterministic hash, documented) avoids new deps.
* Writes: temp file + `rename` (atomic); index bounded (e.g. 1024 entries, FIFO eviction with `tracing::warn!` on drop of live entries).
* Read path: cache hit → instant `StationIdentity` (both name and art), zero network. Miss → waterfall → populate.
* Mock: `StationCache` pure-IO is testable with `ScopedTempDir`; network side stays behind `StreamArtResolverMock` (`set_radio_browser_by_url(url, identity)` style setter added to the mock).
* Note: `stations.toml` logos are already persistent files installed by `scripts/install_moode_station_logos.sh` — cache stores *fetched* bytes only, not copies of manifest logos.

**5.4 Crate searches (§5.2 compliance):** `cargo search mpd playlist / m3u parser / radio browser` performed — `mpd_client` covers the protocol (EXTINF titles come back via `listplaylistinfo`, so **no hand-rolled M3U parsing**), Radio-Browser is a simple REST GET already established in `stream_art.rs`. **No new dependencies required** (uses existing `ureq`, `serde_json`, `lru`, `regex` under `stream-art`). If implementation reveals a gap, §5.3 user prompt before adding any crate.

---

## 6. `services/screen-manager` — Worker & Shared State

**6.1 New module `src/ui/playlists.rs`** — pure row/state transforms (mirror `src/ui/bt_devices.rs`):

```rust
pub struct PlaylistSharedUpdate {
    pub generation: u64,                       // bumped per open; stale results dropped
    pub playlists: Option<Vec<PlaylistSummary>>,
    pub stations: Option<(PlaylistName, Vec<StationRowData>)>,
    pub status: BrowseStatus,                  // Idle | Loading | Ready | Error(Box<str>)
    pub images: Vec<(usize /*row*/, slint::Image)>,  // incremental thumbnail arrivals
    pub playing: Option<(PlaylistName, u32)>,  // row highlight / confirmation
}
pub enum PlaylistCommand {
    ListPlaylists { generation: u64, reply: oneshot::Sender<…> },   // or shared-state only
    OpenPlaylist { generation: u64, name: PlaylistName },
    PlayStation  { generation: u64, name: PlaylistName, index: u32 },
    ResolveThumbs { generation: u64, name: PlaylistName, entries: Vec<PlaylistEntry> },
}
pub struct PlaylistCommandQueue(Arc<Mutex<VecDeque<PlaylistCommand>>>);  // clone of MpdCommandQueue pattern
```

**6.2 New worker `spawn_playlist_worker`** (in `src/ui/sources_worker.rs`, sibling of `spawn_mpd_monitor_worker`): std thread + `tokio::runtime::Builder::new_current_thread()` + `rt.block_on(run_playlist_worker(...))`, owning a cloned `MpdDevice` + `StreamArtResolver` + `StationCache`. Behavior:

* Boot: `info!` logs resolved config (mpd endpoint, manifest path, cache dir) — §4.6 boot visibility.
* `OpenPlaylist`: `list_playlist` → publish rows immediately (names: EXTINF or `…` placeholder while resolving) → kick per-entry identity/art resolution with **bounded concurrency (3)** and per-entry HTTP budget; each completion publishes incremental `images`/name updates tagged with `generation` (stale generations dropped by the render timer — mirrors `ArtTracker` cancel-on-new-key).
* `PlayStation`: `play_playlist_at(name, index, Replace)` → on success `info!` + close overlay (R3 UX); on `Err` publish `Error` for a toast/snackbar (optional; log `warn!` minimum).
* Reconnect/backoff identical to `run_mpd_worker`'s subscriber loop (worker must never die permanently — Tier-1 rule).
* Spawned from `runtime.rs` alongside the other workers (near lines 297–331); `running: &Arc<AtomicBool>` respected.

**6.3 Render-thread application:** the existing 50 ms sync timer (`src/ui/runtime.rs:357–384`) drains `PlaylistSharedUpdate` → builds `Rc<VecModel<PlaylistRow>>` / `Rc<VecModel<StationRow>>` (Slint structs incl. `art: image`) → `window.set_playlist_rows(...)` guarded by `generation` + change checks (single source of truth: Rust owns models, Slint owns display; no shadow atomics).

**Dependencies:** none new — `speaker-mpd = { workspace = true, features = ["stream-art"] }` already present (`Cargo.toml:19`).

---

## 7. UI (Slint)

**7.1 Icon:** copy `/mnt/c/Users/Deepak/Downloads/radio-svgrepo-com.svg` → `assets/icons/radio.svg` (black-fill, `viewBox 0 -2 32 32`; tinted via `colorize:` like every other icon). *(Copied as part of worktree setup.)*

**7.2 `ui/now_playing.slint` — the button (R2):**
* `callback playlists_clicked();` next to `visualizer_clicked()` (~line 302).
* New `playlist_btn := OutlineIconButton` chained left of `visualizer_btn`: `x: visualizer_btn.x - self.width - 12px; y: visualizer_btn.y; icon: @image-url("../../../assets/icons/radio.svg"); tooltip: "Playlists";` same sizing/tokens as siblings (all geometry dynamic — `M-SLINT-MATH-LAYOUT`).
* Forward through the 3-hop chain: `ui/viewport.slint` (~111–115) → `ui/appwindow.slint` callbacks (~301–333 / mounting ~440–500) → `AppShell` handler in `setup_navigation_callbacks`/`setup_callbacks` (`shell.rs`).

**7.3 New `ui/playlist_browser.slint` — copy the `bluetooth_devices.slint` pattern:**
* `export struct PlaylistRow { name: string, subtitle: string, }` and `export struct StationRow { name: string, subtitle: string, art: image, is_playing: bool, }`.
* `export component PlaylistBrowserScreen inherits Rectangle` with `in property <int> level;` (0 = playlists, 1 = stations — set from Rust, never shadowed), `OverlayAppBar { title; back trailing at level 1; close.svg }`, `Flickable` + `for row in rows` card list (explicit `content_height()`, empty state, bottom fade, thin scrollbar — all from `BtDevicesList`), row card = 48 px thumbnail (`Image { source: row.art; }`) + name + subtitle, loading/error states.
* Row actions: station tap → `station_activated(index)`; playlist tap → `playlist_activated(name)` (drill in); optional trailing `play.svg` on playlist rows → plays index 0 (include only if it stays trivial).

**7.4 `ui/appwindow.slint`:**
* `in-out property <bool> playlist_browser_open;` + opacity (follow `source_switcher_*`/`bt_devices_open` patterns).
* `if root.playlist_browser_open : PlaylistBrowserScreen { ... }` mounted near the BT screen (~528); `open_playlist_browser()` / `close_playlist_browser()` functions like `open_bt_devices()`/`close_bt_devices()` (~337–361) incl. `app_bar_back()` handling for level 1 → level 0 → close.
* Register in every overlay participation set: `is_animating` (~139), overlay backdrop prep/close conditions (~109, ~176–196), and the backdrop-capture tracker `Keep` rules (§4.5 "never re-capture frozen snapshots").

**7.5 Behavior notes:** tapping a station plays and **closes the overlay** back to Now Playing (existing `mpd-monitor` then updates title/cover via #113 waterfall, and audio-manager auto-switches source). Scrim/backdrop: full-screen opaque route like `BluetoothDevicesScreen` (precedent) — simplest and avoids the fragile backdrop-capture path; revisit only if design asks for translucency.

---

## 8. Error & Edge Handling

| Case | Behavior |
|---|---|
| No playlists on device | Empty state: "No playlists saved" + icon |
| MPD unreachable at open | `status = Error` with retry affordance; worker keeps reconnecting (backoff), never exits |
| Entry without EXTINF + unresolvable name | Row name falls back to hostname (never raw URL); subtitle stays empty |
| Resolution/network failure (transient) | Row renders name-only; art retried on next open (bounded `last_failed` backoff like `ArtTracker`) |
| Huge playlist (100s entries) | Rows render immediately (names from `listplaylistinfo`); thumbnails stream in, bounded concurrency |
| User navigates away mid-resolve | Generation bump drops all in-flight publishes |
| Overlay open during source switch / playback | Independent of playback; `is_playing` highlight from shared status |
| `database=false` | Irrelevant: only saved-playlist commands used (verified against `docs/mpd_plan.md:54`) |
| Poisoned mutexes | `lock().unwrap_or_else(PoisonError::into_inner)` + `warn!` (existing convention) |

---

## 9. Testing & Coverage (§3, §4.4)

* **`crates/mpd/tests/playlist_integration.rs`** (new): fake in-process MPD server (reuse `spawn_fake_mpd_server` harness from `mpd_integration.rs`) asserting wire text `listplaylists`, `listplaylistinfo <name>`, `clear`, `load <name>`, `play <idx>`; ACK → `is_command_failed()`; mock flow (`set_playlists`, `set_playlist_entries`, command recording, fault injection); `PlaylistName` validation + `display_name()` table tests (incl. `bollywood`/`stream_art_test`/mixed-case/no-ext/empty).
* **`crates/mpd/tests/station_resolve_integration.rs`** (new): name waterfall tiers with `StreamArtResolverMock` + manifest fixtures; Radio-Browser `byurl` JSON parsing from committed fixture strings (no network); `StationCache` in `ScopedTempDir` — hit/miss/atomic write/eviction/corrupt index recovery; hostname fallback; `icy-name` header parsing from synthetic headers.
* **`services/screen-manager/tests/playlist_browser_integration.rs`** (new): worker end-to-end with `MpdDevice::new_mocked()` + `StreamArtResolver::new_mocked()` + temp cache — open playlist → rows published; stale generation dropped; `PlayStation` records `play_playlist_at` mock command; error status path; row-model transforms (name fallback, image attach).
* **UI wiring**: extend existing shell/daemon integration tests to open/close the overlay and invoke callbacks (same style as `ui_shell_integration.rs` source-switcher/now-playing tests).
* **Gates (in order, before any push):** `cargo fmt --all -- --check` → `cargo clippy --workspace --all-targets -- -D warnings` → `cargo llvm-cov --workspace --target x86_64-unknown-linux-gnu --fail-under-lines 85 --fail-under-functions 85` → `cargo build --target aarch64-unknown-linux-gnu --release --bins`. Remember rule 96: purge `target/*/build/screen-manager-*` + `.fingerprint/screen-manager-*` after `.slint` edits.

---

## 10. Implementation Phases

1. **Phase 1 — mpd playlist protocol:** `src/playlist.rs`, `MpdDevice` methods, mock extensions, tests. Gate: fmt/clippy/mpd-crate coverage.
2. **Phase 2 — station identity + persistent cache:** waterfall, `StationCache`, `resolve_art_for_url` fast path, mock setters, tests. (All §5.)
3. **Phase 3 — screen-manager worker:** `src/ui/playlists.rs`, `spawn_playlist_worker`, shared-state drain in sync timer, spawn wiring, tests.
4. **Phase 4 — UI:** `radio.svg`, `now_playing.slint` button + 3-hop callback chain, `playlist_browser.slint`, `appwindow.slint` open/close/back/backdrop sets, shell handlers, tests.
5. **Phase 5 — full gates + Pi verification:** full workspace gate run; on-device (read-only per §1): copy binaries to `/tmp`, exercise against `bollywood.m3u` + `stream_art_test.m3u`, confirm `journalctl` boot/lifecycle logs, confirm auto source switch to `rmpd` on play, confirm thumbnails appear twice (cold cache → warm cache, second open instant). Deploy via `scripts/deploy_binaries.sh` **only on explicit user request**.

---

## 11. Open Questions (non-blocking defaults chosen)

* Append-to-queue affordance: **v1 = Replace only** (drop `PlaylistLoadMode::Append` if no caller — anti-bloat).
* Playlist row subtitle: **station count** (e.g. `12 stations`). Each level-0 row probes the playlist with the same `listplaylistinfo` the level-1 view uses (`Vec::len()`); a failed probe renders a blank subtitle rather than a wrong number. The free `last_modified` timestamp from `listplaylists` stays on `PlaylistSummary` (domain data) but is no longer displayed — a raw ISO timestamp reads as noise next to the station count.
* Station row subtitle: trailing parenthesised technical info from the EXTINF label (`(FLAC)` → `FLAC`, `(ICY MP3)` → `ICY - MP3`) is split out of the displayed name by `speaker_mpd::split_station_label`; a bare `Live` qualifier is dropped because every playlist entry is a live stream.
* Station row highlight while playing (pre-Now-Playing): **yes**, cheap via shared `playing` state.
* Back/Close advances the browse generation through the Rust `playlist_back_pressed` callback (Slint must not mutate the level directly), so a late `list_playlist` reply cannot re-open the stations level. The station browser does not force `is_animating`: property changes dirty the window on thumbnail arrival, and a perpetual frame driver would pin the Pi 3 CPU.
* Tapping a station keeps the browser open until the worker reports the result: success publishes `close_browser`, failure publishes `Error` with the MPD reason. The single pending render-thread delta merges same-generation publishes (stations/status/images/names) rather than replacing them, so concurrent thumbnail arrivals cannot drop the `Ready` rows.
* Back from a failed station play resets status to `Ready` (level-0 list is already loaded) and clears `error_text`; re-Open resets to `Idle`. Incremental resolved-name deltas carry the split technical info into `subtitle`, not just the clean name.
* `StationCache` refuses a world-readable directory (fails closed to in-memory), serializes writers on a dedicated `write_lock` so `put` never holds the state mutex across disk I/O, and deletes evicted blobs only after the new index is durable. Mock worker sessions use `StationCache::in_memory` — no per-process temp directory leak.
* Thumbnail tests drive the worker through `OpenPlaylist` (the same command the UI sends); there is no test-only `ResolveThumbs` command variant. `merge_playlist_update` ORs `close_browser` only from the incoming delta (never sets it unconditionally) and clears any pending same-generation error after all fields merge, so neither a premature close nor a retry race can occur.
* A late publish from a thumbnail batch spawned under an older generation is dropped by `merge_playlist_update` (only a strictly newer generation may replace the pending slot), so navigation cannot be undone by an in-flight art task. Manifest-matched stations keep their authoritative name but still harvest the by-URL favicon. A URI with no displayable host maps to the shared `UNKNOWN_STATION_LABEL` — never the raw URL.
* Identity resolution may already carry a Radio-Browser favicon; the thumbnail worker publishes/caches that as the fallback when the by-name logo lookup misses. A configured `default_logo` never outranks that real station art. The mocked MPD rejects out-of-range indexes even for listed playlists with no configured entries, matching real hardware.
* Radio-Browser identity lookup uses the exact `/json/stations/byurl?url=…` endpoint and validates the returned record's `url`/`url_resolved`; the fuzzy `/search?url=` endpoint could label an unregistered stream with an unrelated station's name and favicon.
* A new `OpenPlaylist` aborts the previous thumbnail batch instead of waiting for slow art lookups; its handle is still awaited to re-raise observed panics, and generation checks drop its late deltas. Shutdown checks `running` at the top of the per-entry waterfall, so joining the worker waits only for the three in-flight tasks and a 100-station degraded playlist cannot delay exit for minutes; queued art-lookup gates prove the fourth entry is never spawned after `running = false`.
* Level-0 rows publish as `Ready` immediately with blank subtitles; station counts arrive in one `listplaylistinfo` command list (`MpdDevice::list_playlist_counts`) and patch the same generation. A slow/failing batch can no longer hide known playlists behind `Loading`, and it never invents counts. The TCP fake-MPD test now exercises the `command_list_ok_begin`/`list_OK` framing and per-list length parsing, not only the mock backend.
* The playlist browser's indeterminate Loading spinner is an explicit **top-level** `is_animating` disjunct (`playlist_browser_is_open && playlist_status == 1`) so a slow MPD browse does not freeze its frames; placing it inside the `bt_devices_open` group would still freeze it whenever Bluetooth is idle. Ready/Error/closed states keep the render loop idle. Slint's numeric status discriminants are documented in `playlist_browser.slint` and pinned by compile-time assertions in the integration test, and the shell test samples `is_animating` with the Now Playing base clause disabled.
* Tests for the two-phase level-0 publish wait for counted subtitles rather than the first `playlists.is_some()` snapshot, so a cross-core sample cannot grab the transient blank-subtitle rows. Worker-resource construction stays in `Session::start` (before `run_event_loop`), matching `spawn_mpd_monitor_worker`; moving it into threads is deferred Tier 3, not a render-thread defect.
* Cache blob I/O is offloaded to Tokio's blocking pool (`get_async`/`put_async`) so a 4 MiB logo read/write cannot stall the 50 ms worker command loop. Row builders use index-only `get_name`; art bytes are decoded before `put_async`, and an undecodable cached blob falls through to the waterfall. A resolved name is persisted as a name-only entry even when no art exists, so later browses are offline while only art retries; hostname fallbacks are not persisted.
* Closing the browser bumps the generation just like Back and re-Open, so a late station publish cannot write rows into the closed overlay. `host_display("")` returns `UNKNOWN_STATION_LABEL`, IPv6 zone IDs are trimmed to the bracketed address (`[fe80::1%eth0]` → `[fe80::1]`), and `display_playlist_name` falls back to the raw filename when separator-only stems normalize to empty, upholding the non-empty `display_name` invariant at the producing boundary.
* A new-generation publish replaces the pending merge slot wholesale, so an old `Error` status/error text cannot leak into the next browse; a regression test now asserts an `Idle` delta from a newer generation clears the old failure. PR-Agent's v19 body paired a "syscalls not mockable" title with this unrelated fix recipe; per `AGENTS.md` triage the mismatched patch was treated as untrusted, and the `StationCache` mockability demand stays deferred Tier 3 (`M-MOCKABLE-SYSCALLS`, `M-BEST-EFFORT-PERSISTENCE`).
* Deferred Tier 3 (separate tech-debt PR): removing the unused `PlaylistCommand::OpenPlaylist.display_name` payload, extracting long worker/apply functions, deduplicating one-shot mock gates, introducing a canonical `StationCacheError` for best-effort writes, and injecting a mockable filesystem backend into `StationCache`. Also deferred: rewording the whitespace-only `PlaylistName` error and replacing the `const`-context `NonZeroUsize::new(...).expect(...)` proof with a `const _: () = assert!(...)` block (style-only; both are compile-time checked today). Rejected as inapplicable: rejecting `+`/`-` prefixes in `PlaylistName` (the strict-signed-input rule applies to hex address parsers, and real playlist titles may legitimately start with those characters) and replacing the bounded `await_publish` poll with a condvar (the shared slot has no notification source; a fixed 3 s deadline with a specific predicate is the intended hermetic wait).
* Worker boot logs the resolved manifest path, cache directory, and disk/memory cache mode. Incremental name deltas are tested with a matching window generation so the assertion proves application, not silent stale-drop. Slint `Math.max` is a variadic macro; the three-argument scrim-opacity expression is valid.
* EXTINF titles that look like absolute URLs (`speaker_mpd::is_url_like`) take the same identity waterfall / hostname fallback as missing titles — never rendered verbatim. The worker highlights the playing row from `MpdStatus.current_track.file` matched against playlist entry URIs.
* A name-only cache hit retries the art waterfall and persists recovered logos; a prior transient art failure is not permanent. A generic `default_logo` / `ArtSource::None` result is displayed but cached as `image_bytes: None` so a favicon or manifest rule appearing later is still discovered on the next browse. Cache blobs are content-addressed (`art-<url-hash>-<content-hash>.img`) so a failed index write cannot overwrite committed art. `cache.put` failures are logged by the caller, not propagated — a full station list must survive an unwritable cache directory; the `io::Result` return exists only to enable that warning and failure-injection tests. Structured `tracing` fields use `err.summary()` so a captured backtrace cannot corrupt journal lines.
* `PlaylistName` rejects `.` and `..` as defense-in-depth. HTTP `User-Agent` uses `CARGO_PKG_VERSION` from a single constant. Radio-Browser stays pinned to the verified-live `de1.api.radio-browser.info` node — the generic `api.radio-browser.info` name currently answers with a Netlify 404 and must not be substituted.
* icy-name probe tier: implement only if tiers 2–3 fail on real streams during Pi verification.
