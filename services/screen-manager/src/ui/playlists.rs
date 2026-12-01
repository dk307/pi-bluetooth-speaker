//! Playlist browser: pure row/update transformations shared by the shell
//! controller and the playlist worker.
//!
//! All functions here are pure so the screen's presentation rules (row fields,
//! image attachment, generation-based stale-result dropping) are host-testable
//! without an MPD connection or a rendered window.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use slint::SharedString;

use crate::daemon::CoverPixelBuffer;

/// One playlist row in the playlists list (level 0).
/// Matches the Slint `PlaylistRow` struct exactly for `VecModel` conversion.
#[derive(Debug, Clone, Default)]
pub struct PlaylistRow {
    /// Raw MPD name (e.g., "bollywood.m3u")
    pub name: SharedString,
    /// Human label (e.g., "Bollywood")
    pub display_name: SharedString,
    /// Station count (e.g. "12 stations"); empty when the count is unknown
    pub subtitle: SharedString,
}

/// One station row in the stations list (level 1).
///
/// Matches the Slint `StationRow` struct exactly for `VecModel` conversion.
/// Uses `Option<CoverPixelBuffer>` (Send+Sync) instead of `slint::Image` for cross-thread passing.
#[derive(Debug, Clone, Default)]
pub struct StationRow {
    /// Human station name (never raw URL)
    pub name: SharedString,
    /// Technical info moved out of the label (e.g. "FLAC", "ICY - MP3")
    pub subtitle: SharedString,
    /// Thumbnail (cached logo or placeholder) - Send+Sync buffer, None = no art yet
    pub art: Option<CoverPixelBuffer>,
    /// Highlight when actively playing
    pub is_playing: bool,
    /// Row index for activation
    pub index: i32,
}

/// Formats the level-0 subtitle for one playlist: its station count.
///
/// `None` means the count could not be fetched (probe failed); an empty
/// subtitle is better than showing a number the playlist does not have.
#[must_use]
pub fn station_count_label(count: Option<usize>) -> SharedString {
    count.map_or_else(SharedString::new, |n| {
        SharedString::from(format!("{n} station{}", if n == 1 { "" } else { "s" }))
    })
}

/// Merges a worker publish into the one pending render-thread delta.
///
/// The shared slot is drained by a 50 ms timer, so several publishes can land
/// before the shell sees any of them. Replacing the slot would drop the
/// station `Ready` rows when a fast thumbnail publish follows, and would drop
/// sibling thumbnails that finish in the same drain window. A publish with a
/// *different* generation supersedes all pending deltas from the old browse.
pub fn merge_playlist_update(pending: &mut PlaylistSharedUpdate, update: PlaylistSharedUpdate) {
    if update.generation < pending.generation {
        // An in-flight thumbnail batch keeps publishing under the generation
        // that spawned it. Its late deltas must never replace the newer
        // browse already pending for the render thread (M-PANIC-ON-BUG for
        // signal-ordering defects).
        tracing::debug!(
            stale = update.generation,
            pending = pending.generation,
            "Dropping stale playlist publish"
        );
        return;
    }
    if pending.generation == update.generation {
        if update.playlists.is_some() {
            pending.playlists = update.playlists;
        }
        if update.stations.is_some() {
            pending.stations = update.stations;
        }
        if update.status != BrowseStatus::Idle {
            pending.status = update.status;
        }
        if update.error_text.is_some() {
            pending.error_text = update.error_text;
        }
        // Only a confirmed successful play carries this flag. Propagating it
        // unconditionally would close the browser on the Loading/Ready/art
        // deltas that share the same 50 ms drain window.
        pending.close_browser |= update.close_browser;
        pending.images.extend(update.images);
        pending.names.extend(update.names);
        if update.playing.is_some() {
            pending.playing = update.playing;
        }
    } else {
        *pending = update;
    }
    // A successful play is terminal regardless of publish order: clear any
    // same-generation failure still pending in the shared slot so
    // `apply_playlist` actually closes instead of showing a stale error.
    if pending.close_browser {
        pending.status = BrowseStatus::Idle;
        pending.error_text = None;
    }
}

/// Commands sent from the render thread to the playlist worker.
#[derive(Debug, Clone)]
pub enum PlaylistCommand {
    /// Open the browser at the playlists level (level 0).
    ListPlaylists { generation: u64 },
    /// Open a specific playlist to show its stations (level 1).
    OpenPlaylist {
        generation: u64,
        name: String,
        display_name: String,
    },
    /// Play a station at `index` inside `name` (replace-mode queue).
    PlayStation {
        generation: u64,
        name: String,
        index: u32,
    },
}

/// Thread-safe FIFO queue for [`PlaylistCommand`]s between the render thread
/// and the playlist worker.
#[derive(Debug, Clone, Default)]
pub struct PlaylistCommandQueue {
    inner: Arc<Mutex<VecDeque<PlaylistCommand>>>,
}

impl PlaylistCommandQueue {
    /// Creates an empty queue.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues a command from the UI thread.
    pub fn push(&self, cmd: PlaylistCommand) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(cmd);
    }

    /// Drains all pending commands in FIFO order on the worker thread.
    #[must_use]
    pub fn drain(&self) -> Vec<PlaylistCommand> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect()
    }
}

/// Browser level: 0 = playlists list, 1 = stations inside a playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaylistLevel {
    #[default]
    Playlists = 0,
    Stations = 1,
}

/// Incremental state pushed from the playlist worker to the render thread.
///
/// `generation` increments on every `ListPlaylists` / `OpenPlaylist` command.
/// The render thread ignores any publish whose `generation` does not match the
/// current expected value, discarding stale results from previous browses.
#[derive(Debug, Clone, Default)]
pub struct PlaylistSharedUpdate {
    /// Monotonically increasing browse generation; stale publishes are dropped.
    pub generation: u64,
    /// Full playlists list (level 0). `None` = no change.
    pub playlists: Option<Vec<PlaylistRow>>,
    /// Stations for the currently opened playlist (level 1).
    /// The tuple is `(playlist_name, stations)`. `None` = no change.
    pub stations: Option<(String, Vec<StationRow>)>,
    /// Browse status for loading/error UI.
    pub status: BrowseStatus,
    /// Specific user-visible failure reason (e.g. a failed `play` command),
    /// overriding [`BrowseStatus::message`] when present.
    pub error_text: Option<Box<str>>,
    /// Set by the worker after a `PlayStation` command succeeds: the shell
    /// closes the browser only once the result is known, so a failure stays
    /// visible instead of silently leaving the previous track playing.
    pub close_browser: bool,
    /// Incremental thumbnail arrivals: `(station_row_index, CoverPixelBuffer)`.
    /// Uses `CoverPixelBuffer` (`SharedPixelBuffer`) which is Send+Sync for
    /// cross-thread passing; the render thread wraps it in `slint::Image`.
    pub images: Vec<(usize, CoverPixelBuffer)>,
    /// Incremental human-name arrivals for rows that had no EXTINF title:
    /// `(station_row_index, resolved name)`.
    pub names: Vec<(usize, SharedString)>,
    /// Currently playing station highlight: `(playlist_name, station_index)`.
    pub playing: Option<(String, u32)>,
}

/// High-level browse state for UI feedback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowseStatus {
    #[default]
    Idle,
    Loading,
    Ready,
    Error,
}

impl BrowseStatus {
    /// Returns a user-visible message for error states.
    #[must_use]
    pub fn message(&self) -> &'static str {
        match self {
            Self::Error => "Failed to load playlists",
            _ => "",
        }
    }
}
