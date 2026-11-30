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
    /// Resolve thumbnails for the stations of `name` (fire-and-forget,
    /// incremental publishes via `images` field in shared state).
    ResolveThumbs {
        generation: u64,
        name: String,
        entries: Vec<speaker_mpd::PlaylistEntry>,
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
    /// Incremental thumbnail arrivals: `(station_row_index, CoverPixelBuffer)`.
    /// Uses `CoverPixelBuffer` (`SharedPixelBuffer`) which is Send+Sync for
    /// cross-thread passing; the render thread wraps it in `slint::Image`.
    pub images: Vec<(usize, CoverPixelBuffer)>,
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
