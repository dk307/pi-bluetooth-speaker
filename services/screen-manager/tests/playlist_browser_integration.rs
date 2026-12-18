#![cfg(feature = "ui")]
//! Integration tests for the two-level Playlist Browser (plan §playlist).
//!
//! Everything here is host-hermetic: the worker runs against
//! `MpdDevice::new_mocked()`, `StreamArtResolver::new_mocked()` and a
//! `ScopedTempDir`-backed `StationCache`, and the shell tests drive the real
//! Slint `MainWindow` through an offscreen mocked framebuffer.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use screen_manager::daemon::{BtSharedUpdate, CoverPixelBuffer, apply_shared_bt_state};
use screen_manager::ui::sources_worker::{join_worker, spawn_playlist_worker_with_resources};
use screen_manager::ui::{
    AppShell, BrowseStatus, Framebuffer, MainWindow, PlaylistCommand, PlaylistCommandQueue,
    PlaylistLevel, PlaylistRow, PlaylistSharedUpdate, StationRow, merge_playlist_update,
    station_count_label,
};
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, Model};
use speaker_common::diag::ScopedTempDir;
use speaker_mpd::{
    MpdDevice, MpdDeviceMock, MpdMockCommand, PlaylistEntry, PlaylistName, PlaylistSummary,
    StationCache, StationIdentity, StationManifest, StationNameSource, StreamArtResolver,
    StreamArtResolverMock,
};

const BOLLYWOOD: &str = "bollywood.m3u";
const STREAM_URL: &str = "http://stream.zeno.fm/8ty8szwpwfeuv";

// Slint's status expressions key on these raw discriminants; pin them at
// compile time so reordering the Rust enum cannot silently break the UI.
const _: () = assert!(BrowseStatus::Idle as i32 == 0);
const _: () = assert!(BrowseStatus::Loading as i32 == 1);
const _: () = assert!(BrowseStatus::Ready as i32 == 2);
const _: () = assert!(BrowseStatus::Error as i32 == 3);

fn shell_with_window() -> AppShell {
    shell_with_window_and_handle().0
}

fn shell_with_window_and_handle() -> (AppShell, Rc<MinimalSoftwareWindow>, Framebuffer) {
    let fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("platform init");
    let shell = AppShell::new(MainWindow::new().expect("MainWindow"));
    shell.window().show().expect("show");
    (shell, window, fb)
}

fn click(window: &MinimalSoftwareWindow, x: f32, y: f32) {
    let position = slint::LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerExited);
}

fn minimal_png_bytes() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([220, 40, 80, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}

fn station(name: &str, index: i32) -> StationRow {
    StationRow {
        name: name.into(),
        subtitle: "FLAC".into(),
        art: None,
        is_playing: false,
        index,
    }
}

fn playlist(name: &str, display_name: &str) -> PlaylistRow {
    PlaylistRow {
        name: name.into(),
        display_name: display_name.into(),
        subtitle: "12 stations".into(),
    }
}

/// Polls `shared` until `ready` accepts the pending publish, returning it.
fn await_publish(
    shared: &Arc<std::sync::Mutex<BtSharedUpdate>>,
    ready: impl Fn(&PlaylistSharedUpdate) -> bool,
) -> Option<PlaylistSharedUpdate> {
    for _ in 0..150 {
        let pending = {
            let guard = shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.playlist.clone()
        };
        if let Some(update) = pending.as_ref()
            && ready(update)
        {
            return pending;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

// ---------------------------------------------------------------------------
// Command queue plumbing
// ---------------------------------------------------------------------------

#[test]
fn command_queue_drains_in_fifo_order() {
    let queue = PlaylistCommandQueue::new();
    assert!(queue.drain().is_empty());

    queue.push(PlaylistCommand::ListPlaylists { generation: 1 });
    queue.push(PlaylistCommand::OpenPlaylist {
        generation: 2,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });
    queue.push(PlaylistCommand::PlayStation {
        generation: 3,
        name: BOLLYWOOD.into(),
        index: 7,
    });

    let drained = queue.drain();
    assert_eq!(drained.len(), 3);
    assert!(
        matches!(drained[0], PlaylistCommand::ListPlaylists { generation: 1 }),
        "first push drains first"
    );
    assert!(
        matches!(
            drained[1],
            PlaylistCommand::OpenPlaylist {
                generation: 2,
                ref name,
                ref display_name,
            } if name == BOLLYWOOD && display_name == "Bollywood"
        ),
        "second push is the OpenPlaylist command"
    );
    assert!(
        matches!(
            drained[2],
            PlaylistCommand::PlayStation {
                generation: 3,
                ref name,
                index: 7,
            } if name == BOLLYWOOD
        ),
        "third push is the PlayStation command"
    );
    assert!(queue.drain().is_empty(), "drain empties the queue");
}

#[test]
fn shared_update_defaults_are_idle_and_empty() {
    let update = PlaylistSharedUpdate::default();
    assert_eq!(update.generation, 0);
    assert!(update.playlists.is_none(), "None means 'no change'");
    assert!(update.stations.is_none());
    assert!(update.images.is_empty());
    assert!(update.playing.is_none());
    assert_eq!(update.status, BrowseStatus::Idle);
}

#[test]
fn level_and_status_enums_match_the_slint_contract() {
    assert_eq!(PlaylistLevel::Playlists as i32, 0);
    assert_eq!(PlaylistLevel::Stations as i32, 1);
    assert_eq!(PlaylistLevel::default(), PlaylistLevel::Playlists);

    assert_eq!(
        BrowseStatus::Idle as i32,
        0,
        "MainWindow keys loading on status == 1"
    );
    assert_eq!(BrowseStatus::Loading as i32, 1);
    assert_eq!(BrowseStatus::Ready as i32, 2);
    assert_eq!(BrowseStatus::Error as i32, 3);
    assert_eq!(BrowseStatus::default(), BrowseStatus::Idle);

    assert_eq!(BrowseStatus::Error.message(), "Failed to load playlists");
    assert_eq!(BrowseStatus::Ready.message(), "");
    assert_eq!(BrowseStatus::Loading.message(), "");
}

#[test]
fn playlist_loading_spinner_keeps_the_render_loop_animating() {
    let shell = shell_with_window();
    // Leave the Now Playing tab so `is_animating`'s base clause does not mask
    // the playlist-specific contributions we are asserting here.
    shell.set_tab(1);
    let w = shell.window();

    w.set_playlist_browser_is_open(true);
    w.set_playlist_status(BrowseStatus::Idle as i32);
    assert!(
        !w.get_is_animating(),
        "an idle playlist overlay has no live animation"
    );

    w.set_playlist_status(BrowseStatus::Loading as i32);
    assert!(
        w.get_is_animating(),
        "the indeterminate loading spinner must keep frames coming during a slow browse"
    );

    w.set_playlist_status(BrowseStatus::Ready as i32);
    assert!(
        !w.get_is_animating(),
        "a loaded list is static and must not pin the render loop"
    );
    w.set_playlist_status(BrowseStatus::Error as i32);
    assert!(
        !w.get_is_animating(),
        "the error panel is static and must not pin the render loop"
    );
}

#[test]
fn row_defaults_are_empty_and_inactive() {
    let playlist_row = PlaylistRow::default();
    assert!(playlist_row.name.is_empty());
    assert!(playlist_row.display_name.is_empty());
    assert!(playlist_row.subtitle.is_empty());

    let station_row = StationRow::default();
    assert!(station_row.name.is_empty());
    assert!(station_row.subtitle.is_empty());
    assert!(station_row.art.is_none());
    assert!(!station_row.is_playing);
    assert_eq!(station_row.index, 0);
}

#[test]
fn merging_playlist_publishes_accumulates_concurrent_deltas() {
    let mut pending = PlaylistSharedUpdate {
        generation: 7,
        stations: Some((BOLLYWOOD.into(), vec![station("A", 0), station("B", 1)])),
        status: BrowseStatus::Ready,
        ..Default::default()
    };
    merge_playlist_update(
        &mut pending,
        PlaylistSharedUpdate {
            generation: 7,
            images: vec![(0, CoverPixelBuffer::new(2, 2))],
            ..Default::default()
        },
    );
    merge_playlist_update(
        &mut pending,
        PlaylistSharedUpdate {
            generation: 7,
            images: vec![(1, CoverPixelBuffer::new(4, 4))],
            names: vec![(0, "Radio Paradise".into())],
            ..Default::default()
        },
    );
    assert_eq!(
        pending.status,
        BrowseStatus::Ready,
        "Idle deltas keep status"
    );
    assert!(
        pending.stations.is_some(),
        "thumbnail deltas keep station rows"
    );
    assert_eq!(pending.images.len(), 2, "sibling thumbnails both survive");
    assert_eq!(pending.names.len(), 1);
}

#[test]
fn a_new_generation_idle_publish_clears_an_older_generation_error() {
    let mut pending = PlaylistSharedUpdate {
        generation: 1,
        playlists: Some(vec![playlist(BOLLYWOOD, "Bollywood")]),
        status: BrowseStatus::Error,
        error_text: Some("MPD connection lost".into()),
        ..Default::default()
    };

    // A new browse publishes `Loading`, but even a bare Idle delta (e.g. the
    // render-thread reset after navigation) must not inherit the old error.
    merge_playlist_update(
        &mut pending,
        PlaylistSharedUpdate {
            generation: 2,
            ..Default::default()
        },
    );

    assert_eq!(
        pending.generation, 2,
        "the new generation replaces the slot"
    );
    assert_eq!(pending.status, BrowseStatus::Idle);
    assert_eq!(pending.error_text, None);
    assert!(
        pending.playlists.is_none(),
        "old-generation rows are dropped"
    );
}

#[test]
fn a_late_thumbnail_from_an_abandoned_browse_cannot_clobber_newer_rows() {
    let mut pending = PlaylistSharedUpdate {
        generation: 2,
        stations: Some((BOLLYWOOD.into(), vec![station("A", 0)])),
        status: BrowseStatus::Ready,
        ..Default::default()
    };
    merge_playlist_update(
        &mut pending,
        PlaylistSharedUpdate {
            generation: 1,
            images: vec![(0, CoverPixelBuffer::new(2, 2))],
            status: BrowseStatus::Loading,
            ..Default::default()
        },
    );
    assert_eq!(pending.generation, 2, "the newer browse stays pending");
    assert!(
        pending.stations.is_some(),
        "a late old-generation thumbnail must not destroy the new rows"
    );
    assert!(pending.images.is_empty());
    assert_eq!(pending.status, BrowseStatus::Ready);
}

#[test]
fn a_successful_play_clears_a_pending_failure_in_the_same_drain() {
    let generation = 1;
    let mut pending = PlaylistSharedUpdate {
        generation,
        status: BrowseStatus::Error,
        error_text: Some("MPD connection lost".into()),
        ..Default::default()
    };
    merge_playlist_update(
        &mut pending,
        PlaylistSharedUpdate {
            generation,
            close_browser: true,
            ..Default::default()
        },
    );
    assert_eq!(pending.status, BrowseStatus::Idle);
    assert_eq!(pending.error_text, None);
    assert!(pending.close_browser);

    // The merged delta must actually close the browser in the shell, even
    // when the failure was applied before the success reached the renderer.
    let shell = shell_with_window();
    let queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&queue);
    let w = shell.window();
    w.invoke_open_playlist_browser();
    shell.apply_playlist(PlaylistSharedUpdate {
        generation,
        status: BrowseStatus::Error,
        error_text: Some("stale failure".into()),
        ..Default::default()
    });
    shell.apply_playlist(pending);
    assert!(
        !w.get_playlist_browser_is_open(),
        "a successful play closes even if an error was applied just before"
    );
    assert_eq!(w.get_playlist_error_text().as_str(), "");
}

#[test]
fn non_close_deltas_never_close_the_browser_in_one_drain() {
    let generation = 9;
    let mut pending = PlaylistSharedUpdate {
        generation,
        status: BrowseStatus::Loading,
        ..Default::default()
    };
    merge_playlist_update(
        &mut pending,
        PlaylistSharedUpdate {
            generation,
            stations: Some((BOLLYWOOD.into(), vec![station("A", 0)])),
            status: BrowseStatus::Ready,
            ..Default::default()
        },
    );
    merge_playlist_update(
        &mut pending,
        PlaylistSharedUpdate {
            generation,
            images: vec![(0, CoverPixelBuffer::new(2, 2))],
            ..Default::default()
        },
    );
    assert!(
        !pending.close_browser,
        "rows and art are not a confirmed play"
    );

    let shell = shell_with_window();
    shell.wire_playlist_commands(&PlaylistCommandQueue::new());
    let w = shell.window();
    w.invoke_open_playlist_browser();
    // `invoke_open_playlist_browser` stamps generation 1; align the window so
    // the merged delta is actually applied instead of dropped as stale.
    w.set_playlist_generation(i32::try_from(generation).expect("test generation"));
    shell.apply_playlist(pending);
    assert_eq!(w.get_playlist_status(), BrowseStatus::Ready as i32);
    assert!(
        w.get_playlist_browser_is_open(),
        "browsing must not be closed by a merged Loading/Ready/art delta"
    );

    // A failed play is never a close signal either.
    let mut pending = PlaylistSharedUpdate {
        generation,
        ..Default::default()
    };
    merge_playlist_update(
        &mut pending,
        PlaylistSharedUpdate {
            generation,
            status: BrowseStatus::Error,
            error_text: Some("MPD connection lost".into()),
            ..Default::default()
        },
    );
    assert!(!pending.close_browser, "failed play keeps the browser open");
}

#[test]
fn a_later_failure_cannot_reopen_a_confirmed_successful_play() {
    let generation = 11;
    let mut pending = PlaylistSharedUpdate {
        generation,
        close_browser: true,
        ..Default::default()
    };
    merge_playlist_update(
        &mut pending,
        PlaylistSharedUpdate {
            generation,
            status: BrowseStatus::Error,
            error_text: Some("late failure".into()),
            ..Default::default()
        },
    );
    assert_eq!(pending.status, BrowseStatus::Idle);
    assert_eq!(pending.error_text, None);
    assert!(pending.close_browser);
}

#[test]
fn merging_a_new_generation_discards_pending_deltas() {
    let mut pending = PlaylistSharedUpdate {
        generation: 1,
        status: BrowseStatus::Ready,
        images: vec![(0, CoverPixelBuffer::new(2, 2))],
        ..Default::default()
    };
    merge_playlist_update(
        &mut pending,
        PlaylistSharedUpdate {
            generation: 2,
            status: BrowseStatus::Loading,
            ..Default::default()
        },
    );
    assert_eq!(pending.generation, 2);
    assert_eq!(pending.status, BrowseStatus::Loading);
    assert!(pending.images.is_empty(), "old-browse art must not leak");
}

#[test]
fn station_count_labels_pluralize_and_stay_blank_when_unknown() {
    assert_eq!(
        station_count_label(None).as_str(),
        "",
        "unknown count is blank"
    );
    assert_eq!(station_count_label(Some(0)).as_str(), "0 stations");
    assert_eq!(station_count_label(Some(1)).as_str(), "1 station");
    assert_eq!(station_count_label(Some(12)).as_str(), "12 stations");
}

// ---------------------------------------------------------------------------
// Shell callbacks: open / back / row actions drive the command queue
// ---------------------------------------------------------------------------

#[test]
fn open_browser_starts_a_fresh_generation_and_lists_playlists() {
    let shell = shell_with_window();
    let queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&queue);

    let w = shell.window();
    assert!(!w.get_playlist_browser_is_open());

    w.invoke_open_playlist_browser();
    assert!(w.get_playlist_browser_is_open());
    assert_eq!(
        w.get_playlist_browser_current_level(),
        PlaylistLevel::Playlists as i32,
        "open always lands on the playlists level"
    );
    assert_eq!(w.get_playlist_generation(), 1, "first open is generation 1");

    let drained = queue.drain();
    assert_eq!(drained.len(), 1, "open enqueues exactly one list command");
    assert!(
        matches!(drained[0], PlaylistCommand::ListPlaylists { generation: 1 }),
        "open pushes ListPlaylists carrying the stamped generation"
    );

    w.invoke_open_playlist_browser();
    assert_eq!(
        w.get_playlist_generation(),
        2,
        "re-open advances the generation"
    );
    assert!(
        matches!(
            queue.drain()[0],
            PlaylistCommand::ListPlaylists { generation: 2 }
        ),
        "the re-open command carries the new generation"
    );
}

#[test]
fn open_browser_without_a_wired_queue_stays_silent() {
    let shell = shell_with_window();
    shell.window().invoke_open_playlist_browser();
    assert!(
        shell.window().get_playlist_browser_is_open(),
        "the overlay still opens so the user sees the empty state"
    );
}

#[test]
fn playlist_row_action_resolves_display_name_and_advances_generation() {
    let shell = shell_with_window();
    let queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&queue);

    let w = shell.window();
    w.invoke_open_playlist_browser();
    let _ = queue.drain();

    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 1,
        playlists: Some(vec![playlist(BOLLYWOOD, "Bollywood")]),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });

    w.invoke_playlist_row_action(slint::SharedString::from(BOLLYWOOD));
    assert_eq!(
        w.get_playlist_generation(),
        2,
        "opening a playlist is a new browse"
    );
    assert_eq!(
        w.get_playlist_display_name().as_str(),
        "Bollywood",
        "the app bar titles level 1 with the human label, not the raw name"
    );
    let drained = queue.drain();
    assert_eq!(drained.len(), 1);
    assert!(
        matches!(
            drained[0],
            PlaylistCommand::OpenPlaylist {
                generation: 2,
                ref name,
                ref display_name,
            } if name == BOLLYWOOD && display_name == "Bollywood"
        ),
        "row action reuses the human label already shown to the user"
    );

    // Unknown rows resolve the display name back to the raw name instead of panicking.
    w.invoke_playlist_row_action(slint::SharedString::from("ghost.m3u"));
    assert_eq!(
        w.get_playlist_display_name().as_str(),
        "ghost.m3u",
        "unknown rows fall back to the raw MPD name"
    );
    assert!(
        matches!(
            queue.drain()[0],
            PlaylistCommand::OpenPlaylist {
                ref name,
                ref display_name,
                ..
            } if name == "ghost.m3u" && display_name == "ghost.m3u"
        ),
        "unknown rows fall back to the raw MPD name"
    );

    // Re-opening starts a fresh browse, so the previous title is cleared.
    w.invoke_open_playlist_browser();
    assert_eq!(w.get_playlist_display_name().as_str(), "");
}

#[test]
fn station_row_action_plays_the_selected_index_and_waits_for_the_result() {
    let shell = shell_with_window();
    let queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&queue);

    let w = shell.window();
    w.invoke_open_playlist_browser();
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 1,
        stations: Some((BOLLYWOOD.into(), vec![station("Hits Of Bollywood", 0)])),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });
    let _ = queue.drain();

    w.invoke_station_row_action(3);
    assert_eq!(
        w.get_playlist_generation(),
        1,
        "playing does not start a new browse"
    );
    assert!(
        w.get_playlist_browser_is_open(),
        "the browser stays open until the worker confirms the play"
    );
    assert!(
        matches!(
            queue.drain()[0],
            PlaylistCommand::PlayStation {
                generation: 1,
                ref name,
                index: 3,
            } if name == BOLLYWOOD
        ),
        "station activation is a replace-mode play at the row index"
    );

    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 1,
        close_browser: true,
        ..PlaylistSharedUpdate::default()
    });
    assert!(
        !w.get_playlist_browser_is_open(),
        "the worker's success delta closes the browser"
    );
}

#[test]
fn a_failed_play_keeps_the_browser_open_with_the_error() {
    let shell = shell_with_window();
    let queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&queue);
    let w = shell.window();
    w.invoke_open_playlist_browser();
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 1,
        stations: Some((BOLLYWOOD.into(), vec![station("Hits Of Bollywood", 0)])),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });

    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 1,
        status: BrowseStatus::Error,
        error_text: Some("MPD connection lost".into()),
        ..PlaylistSharedUpdate::default()
    });
    assert!(
        w.get_playlist_browser_is_open(),
        "failure must stay visible"
    );
    assert_eq!(w.get_playlist_status(), BrowseStatus::Error as i32);
    assert_eq!(w.get_playlist_error_text().as_str(), "MPD connection lost");
}

#[test]
fn back_walks_stations_then_playlists_then_closes() {
    let shell = shell_with_window();
    let queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&queue);
    let w = shell.window();

    w.invoke_open_playlist_browser();
    assert_eq!(w.get_playlist_generation(), 1);
    w.set_playlist_browser_current_level(PlaylistLevel::Stations as i32);

    w.invoke_playlist_back_pressed();
    assert_eq!(
        w.get_playlist_generation(),
        2,
        "back invalidates in-flight work"
    );
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 1,
        stations: Some((BOLLYWOOD.into(), vec![station("Late station", 0)])),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });
    assert_eq!(
        w.get_playlist_browser_current_level(),
        0,
        "a late Ready publish must not re-open the stations level"
    );
    assert_eq!(
        w.get_playlist_current_name().as_str(),
        "",
        "stale station rows are dropped"
    );
    assert!(w.get_playlist_browser_is_open());

    w.invoke_playlist_back_pressed();
    assert!(!w.get_playlist_browser_is_open(), "back at level 0 closes");

    w.invoke_open_playlist_browser();
    assert!(w.get_playlist_browser_is_open());
    w.invoke_close_playlist_browser();
    assert!(!w.get_playlist_browser_is_open());
}

#[test]
fn back_from_a_failed_play_clears_the_error_for_the_playlist_level() {
    let shell = shell_with_window();
    let queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&queue);
    let w = shell.window();

    w.invoke_open_playlist_browser();
    w.set_playlist_browser_current_level(PlaylistLevel::Stations as i32);
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 1,
        status: BrowseStatus::Error,
        error_text: Some("MPD connection lost".into()),
        ..PlaylistSharedUpdate::default()
    });
    assert_eq!(w.get_playlist_status(), BrowseStatus::Error as i32);

    w.invoke_playlist_back_pressed();
    assert_eq!(w.get_playlist_browser_current_level(), 0);
    assert_eq!(
        w.get_playlist_status(),
        BrowseStatus::Ready as i32,
        "the level-0 list stays visible once the station-level error is dismissed"
    );
    assert_eq!(w.get_playlist_error_text().as_str(), "");

    // Re-opening after a failure must also start clean.
    w.invoke_close_playlist_browser();
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 2,
        status: BrowseStatus::Error,
        error_text: Some("still broken".into()),
        ..PlaylistSharedUpdate::default()
    });
    w.invoke_open_playlist_browser();
    assert_eq!(w.get_playlist_status(), BrowseStatus::Idle as i32);
    assert_eq!(w.get_playlist_error_text().as_str(), "");
}

// ---------------------------------------------------------------------------
// apply_playlist: local -> generated conversion, stale drop, thumbnails
// ---------------------------------------------------------------------------

#[test]
fn apply_playlist_publishes_playlist_rows() {
    let shell = shell_with_window();
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        playlists: Some(vec![playlist(BOLLYWOOD, "Bollywood")]),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });

    let w = shell.window();
    let rows = w.get_playlist_browser_rows();
    assert_eq!(rows.row_count(), 1);
    let row = rows.row_data(0).expect("row 0");
    assert_eq!(row.name.as_str(), BOLLYWOOD);
    assert_eq!(row.display_name.as_str(), "Bollywood");
    assert_eq!(row.subtitle.as_str(), "12 stations");
    assert_eq!(w.get_playlist_status(), BrowseStatus::Ready as i32);
    assert_eq!(w.get_playlist_error_text().as_str(), "");
}

#[test]
fn apply_playlist_publishes_station_rows_and_switches_level() {
    let shell = shell_with_window();
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        stations: Some((
            BOLLYWOOD.into(),
            vec![
                station("Hits Of Bollywood", 0),
                station("Bollywood 2010's", 1),
            ],
        )),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });

    let w = shell.window();
    assert_eq!(
        w.get_playlist_browser_current_level(),
        1,
        "stations publish enters level 1"
    );
    assert_eq!(w.get_playlist_current_name().as_str(), BOLLYWOOD);

    let rows = w.get_playlist_browser_station_rows();
    assert_eq!(rows.row_count(), 2);
    assert_eq!(
        rows.row_data(0).expect("row 0").name.as_str(),
        "Hits Of Bollywood"
    );
    assert_eq!(rows.row_data(0).expect("row 0").index, 0);
    assert_eq!(
        rows.row_data(1).expect("row 1").name.as_str(),
        "Bollywood 2010's"
    );
    assert_eq!(rows.row_data(1).expect("row 1").index, 1);
    assert!(
        !rows.row_data(0).expect("row 0").has_art,
        "a fresh row renders the radio-glyph fallback until art resolves"
    );
}

#[test]
fn apply_playlist_surfaces_the_error_status_text() {
    let shell = shell_with_window();
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        status: BrowseStatus::Error,
        ..PlaylistSharedUpdate::default()
    });

    let w = shell.window();
    assert_eq!(w.get_playlist_status(), BrowseStatus::Error as i32);
    assert_eq!(
        w.get_playlist_error_text().as_str(),
        "Failed to load playlists"
    );
}

#[test]
fn apply_playlist_never_lets_an_idle_delta_clear_a_ready_status() {
    let shell = shell_with_window();
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        playlists: Some(vec![playlist(BOLLYWOOD, "Bollywood")]),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });
    let w = shell.window();
    assert_eq!(w.get_playlist_status(), BrowseStatus::Ready as i32);

    // Thumbnail and playing-only publishes carry the `Idle` sentinel. The
    // screen keys list visibility on `Ready`, so applying it would blank the
    // browser the moment art resolves.
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        images: vec![],
        ..PlaylistSharedUpdate::default()
    });
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        playing: Some((BOLLYWOOD.into(), 0)),
        ..PlaylistSharedUpdate::default()
    });

    assert_eq!(
        w.get_playlist_status(),
        BrowseStatus::Ready as i32,
        "an idle delta must not knock the browse out of Ready"
    );
    assert_eq!(w.get_playlist_error_text().as_str(), "");
    assert_eq!(w.get_playlist_browser_rows().row_count(), 1);
}

#[test]
fn apply_playlist_drops_publishes_from_an_older_generation() {
    let shell = shell_with_window();
    let w = shell.window();

    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        playlists: Some(vec![playlist("current.m3u", "Current")]),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });
    assert_eq!(w.get_playlist_browser_rows().row_count(), 1);

    // A new browse stamps generation 1; anything still in flight for
    // generation 0 must be discarded rather than clobbering the fresh list.
    w.set_playlist_generation(1);
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        playlists: Some(vec![playlist("stale.m3u", "Stale")]),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });

    assert_eq!(
        w.get_playlist_generation(),
        1,
        "stale publish cannot rewind the stamp"
    );
    let rows = w.get_playlist_browser_rows();
    assert_eq!(rows.row_count(), 1);
    assert_eq!(
        rows.row_data(0).expect("row 0").name.as_str(),
        "current.m3u"
    );
}

#[test]
fn apply_playlist_attaches_incremental_thumbnails_to_existing_rows() {
    let shell = shell_with_window();
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        stations: Some((BOLLYWOOD.into(), vec![station("Hits Of Bollywood", 0)])),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });

    let rows = shell.window().get_playlist_browser_station_rows();
    assert_eq!(
        rows.row_data(0).expect("row 0").art.size().width,
        0,
        "rows start without art"
    );
    assert!(
        !rows.row_data(0).expect("row 0").has_art,
        "rows without art fall back to the radio glyph"
    );

    let buffer = CoverPixelBuffer::new(4, 4);
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        images: vec![(0, buffer)],
        ..PlaylistSharedUpdate::default()
    });

    let rows = shell.window().get_playlist_browser_station_rows();
    assert_eq!(
        rows.row_data(0).expect("row 0").art.size().width,
        4,
        "thumbnail is attached to the row it was resolved for"
    );
    assert!(
        rows.row_data(0).expect("row 0").has_art,
        "a decoded thumbnail replaces the fallback glyph"
    );
}

#[test]
fn apply_playlist_replaces_the_hostname_fallback_with_a_resolved_name() {
    let shell = shell_with_window();
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        stations: Some((BOLLYWOOD.into(), vec![station("stream.zeno.fm", 0)])),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        names: vec![(0, "Radio Paradise (FLAC)".into())],
        ..PlaylistSharedUpdate::default()
    });

    let rows = shell.window().get_playlist_browser_station_rows();
    let row = rows.row_data(0).expect("row 0");
    assert_eq!(row.name.as_str(), "Radio Paradise");
    assert_eq!(row.subtitle.as_str(), "FLAC");
}

#[test]
fn apply_playlist_highlights_only_the_playing_station() {
    let shell = shell_with_window();
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        stations: Some((
            BOLLYWOOD.into(),
            vec![
                station("Hits Of Bollywood", 0),
                station("Bollywood 2010's", 1),
            ],
        )),
        status: BrowseStatus::Ready,
        ..PlaylistSharedUpdate::default()
    });

    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        playing: Some((BOLLYWOOD.into(), 1)),
        ..PlaylistSharedUpdate::default()
    });

    let rows = shell.window().get_playlist_browser_station_rows();
    assert!(!rows.row_data(0).expect("row 0").is_playing);
    assert!(
        rows.row_data(1).expect("row 1").is_playing,
        "the row matching (playlist, index) is the only one highlighted"
    );

    // A publish for a playlist the user has navigated away from must not
    // re-mark rows by bare index.
    shell.apply_playlist(PlaylistSharedUpdate {
        generation: 0,
        playing: Some(("other.m3u".into(), 0)),
        ..PlaylistSharedUpdate::default()
    });
    let rows = shell.window().get_playlist_browser_station_rows();
    assert!(!rows.row_data(0).expect("row 0").is_playing);
    assert!(rows.row_data(1).expect("row 1").is_playing);
}

#[test]
fn shared_state_playlist_branch_reaches_the_shell() {
    let shell = shell_with_window();
    let shared = Arc::new(std::sync::Mutex::new(BtSharedUpdate {
        playlist: Some(PlaylistSharedUpdate {
            generation: 0,
            playlists: Some(vec![playlist(BOLLYWOOD, "Bollywood")]),
            status: BrowseStatus::Ready,
            ..PlaylistSharedUpdate::default()
        }),
        ..BtSharedUpdate::default()
    }));

    apply_shared_bt_state(&shell, &shared);

    let rows = shell.window().get_playlist_browser_rows();
    assert_eq!(rows.row_count(), 1);
    assert_eq!(rows.row_data(0).expect("row 0").name.as_str(), BOLLYWOOD);
    assert!(
        shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .playlist
            .is_none(),
        "the update is consumed, not re-applied every frame"
    );
}

// ---------------------------------------------------------------------------
// Worker: mocked MPD + mocked resolver + temp station cache
// ---------------------------------------------------------------------------

/// Everything a playlist-worker test needs: shared state, the stop flag, the
/// command queue, and the three mocked collaborators (MPD, art resolver,
/// station cache) plus the temp dir that owns the cache.
struct WorkerHarness {
    shared: Arc<Mutex<BtSharedUpdate>>,
    running: Arc<AtomicBool>,
    commands: PlaylistCommandQueue,
    device: MpdDevice,
    mock: MpdDeviceMock,
    resolver: StreamArtResolver,
    resolver_mock: StreamArtResolverMock,
    cache: StationCache,
    _dir: ScopedTempDir,
}

fn mocked_worker(prefix: &str) -> WorkerHarness {
    let (device, mock) = MpdDevice::new_mocked();
    let (resolver, resolver_mock) = StreamArtResolver::new_mocked(StationManifest::default());
    let dir = ScopedTempDir::new(prefix);
    let cache = StationCache::at_with_capacity(
        dir.path(),
        std::num::NonZeroUsize::new(64).expect("64 != 0"),
    )
    .expect("station cache dir");
    WorkerHarness {
        shared: Arc::new(Mutex::new(BtSharedUpdate::default())),
        running: Arc::new(AtomicBool::new(true)),
        commands: PlaylistCommandQueue::new(),
        device,
        mock,
        resolver,
        resolver_mock,
        cache,
        _dir: dir,
    }
}

#[test]
fn worker_lists_playlists_then_opens_a_playlist_and_plays_a_station() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        cache,
        _dir,
        ..
    } = mocked_worker("playlist-worker-list");

    mock.set_playlists(vec![
        PlaylistSummary::new(BOLLYWOOD, Some("2026-11-27T05:10:28Z")).expect("summary"),
        PlaylistSummary::new("stream_art_test.m3u", Some("2026-11-28T05:20:39Z")).expect("summary"),
    ]);
    mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![
            PlaylistEntry::new(STREAM_URL, Some("Hits Of Bollywood"), None, 0),
            PlaylistEntry::new(
                "https://drive.uber.radio/uber/bollywood2010s/icecast.audio",
                Some("Bollywood 2010's"),
                None,
                1,
            ),
        ],
    );

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::ListPlaylists { generation: 1 });
    let listed = await_publish(&shared, |u| u.playlists.is_some()).expect("playlists publish");
    assert_eq!(listed.generation, 1);
    assert_eq!(listed.status, BrowseStatus::Ready);
    let rows = listed.playlists.expect("playlists");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name.as_str(), BOLLYWOOD);
    assert_eq!(rows[0].display_name.as_str(), "Bollywood");
    assert_eq!(rows[1].display_name.as_str(), "Stream Art Test");
    assert!(
        mock.commands()
            .iter()
            .any(|c| matches!(c, MpdMockCommand::ListPlaylists)),
        "the worker actually queried MPD"
    );

    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 2,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });
    let opened = await_publish(&shared, |u| u.stations.is_some()).expect("stations publish");
    assert_eq!(opened.generation, 2);
    assert_eq!(opened.status, BrowseStatus::Ready);
    let (name, stations) = opened.stations.expect("stations");
    assert_eq!(name.as_str(), BOLLYWOOD);
    assert_eq!(stations.len(), 2);
    assert_eq!(stations[0].name.as_str(), "Hits Of Bollywood");
    assert_eq!(stations[0].index, 0);
    assert_eq!(
        stations[0].subtitle.as_str(),
        "",
        "no technical info means no filler subtitle"
    );
    assert_eq!(stations[1].name.as_str(), "Bollywood 2010's");

    commands.push(PlaylistCommand::PlayStation {
        generation: 2,
        name: BOLLYWOOD.into(),
        index: 1,
    });
    for _ in 0..100 {
        if mock
            .commands()
            .iter()
            .any(|c| matches!(c, MpdMockCommand::PlayPlaylistAt { index: 1, .. }))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        mock.commands().iter().any(
            |c| matches!(c, MpdMockCommand::PlayPlaylistAt { name, index: 1 } if name.as_ref() == BOLLYWOOD)
        ),
        "the station tap reaches MPD as clear + load + play"
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_reports_station_counts_as_the_playlist_subtitle() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        cache,
        _dir,
        ..
    } = mocked_worker("playlist-worker-counts");

    mock.set_playlists(vec![
        PlaylistSummary::new(BOLLYWOOD, None::<&str>).expect("summary"),
        PlaylistSummary::new("stream_art_test.m3u", None::<&str>).expect("summary"),
    ]);
    mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![
            PlaylistEntry::new(STREAM_URL, Some("Hits Of Bollywood"), None, 0),
            PlaylistEntry::new(STREAM_URL, Some("Bollywood 2010's"), None, 1),
        ],
    );
    mock.set_playlist_entries(
        &PlaylistName::new("stream_art_test.m3u").expect("name"),
        vec![PlaylistEntry::new(STREAM_URL, Some("Station A"), None, 0)],
    );

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::ListPlaylists { generation: 1 });
    // The worker publishes rows twice: immediately with blank subtitles, then
    // after the batched probe with counts. Waiting only for `playlists.is_some()`
    // can sample the first snapshot on another core and fail intermittently.
    let listed = await_publish(&shared, |u| {
        u.playlists
            .as_ref()
            .is_some_and(|rows| rows.len() == 2 && rows.iter().all(|row| !row.subtitle.is_empty()))
    })
    .expect("playlists publish with counted subtitles");
    let rows = listed.playlists.expect("playlists");
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0].subtitle.as_str(),
        "2 stations",
        "subtitle counts the playlist's stations"
    );
    assert_eq!(
        rows[1].subtitle.as_str(),
        "1 station",
        "a single station is not pluralized"
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

struct ReleaseOnDrop(mpsc::Sender<()>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[test]
fn worker_publishes_playlist_rows_before_count_probe_completes() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        cache,
        ..
    } = mocked_worker("playlist-worker-early-rows");

    mock.set_playlists(vec![
        PlaylistSummary::new(BOLLYWOOD, None::<&str>).expect("summary"),
        PlaylistSummary::new("stream_art_test.m3u", None::<&str>).expect("summary"),
    ]);
    mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![PlaylistEntry::new(STREAM_URL, Some("A"), None, 0)],
    );
    mock.set_playlist_entries(
        &PlaylistName::new("stream_art_test.m3u").expect("name"),
        vec![PlaylistEntry::new(STREAM_URL, Some("B"), None, 0)],
    );

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    mock.gate_list_playlist_counts(entered_tx, release_rx);
    let release_guard = ReleaseOnDrop(release_tx);

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::ListPlaylists { generation: 5 });
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker reached the batched count probe");

    let early = {
        let guard = shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.playlist.clone().expect("early playlist publish")
    };
    assert_eq!(early.generation, 5);
    assert_eq!(early.status, BrowseStatus::Ready);
    let rows = early.playlists.expect("rows are already known");
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter().all(|row| row.subtitle.is_empty()),
        "counts are not known yet, so subtitles must stay blank"
    );

    drop(release_guard);
    let counted = await_publish(&shared, |u| {
        u.generation == 5
            && u.playlists.as_ref().is_some_and(|rows| {
                rows.len() == 2 && rows.iter().any(|row| !row.subtitle.is_empty())
            })
    })
    .expect("counted publish after the batch returns");
    let rows = counted.playlists.expect("counted rows");
    assert_eq!(rows[0].subtitle.as_str(), "1 station");
    assert_eq!(rows[1].subtitle.as_str(), "1 station");

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_splits_station_technical_info_into_the_subtitle() {
    let playlist = "stream_art_test.m3u";
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        cache,
        _dir,
        ..
    } = mocked_worker("playlist-worker-labels");

    mock.set_playlists(vec![
        PlaylistSummary::new(playlist, None::<&str>).expect("summary"),
    ]);
    mock.set_playlist_entries(
        &PlaylistName::new(playlist).expect("name"),
        vec![
            PlaylistEntry::new(STREAM_URL, Some("SomaFM Groove Salad (ICY MP3)"), None, 0),
            PlaylistEntry::new(STREAM_URL, Some("Radio Paradise Main Mix (FLAC)"), None, 1),
            PlaylistEntry::new(STREAM_URL, Some("Hits Of Bollywood"), None, 2),
        ],
    );

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 1,
        name: playlist.into(),
        display_name: "Stream Art Test".into(),
    });
    let opened = await_publish(&shared, |u| u.stations.is_some()).expect("stations publish");
    let (_, stations) = opened.stations.expect("stations");
    assert_eq!(stations.len(), 3);
    assert_eq!(stations[0].name.as_str(), "SomaFM Groove Salad");
    assert_eq!(stations[0].subtitle.as_str(), "ICY - MP3");
    assert_eq!(stations[1].name.as_str(), "Radio Paradise Main Mix");
    assert_eq!(stations[1].subtitle.as_str(), "FLAC");
    assert_eq!(stations[2].name.as_str(), "Hits Of Bollywood");
    assert_eq!(stations[2].subtitle.as_str(), "");

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_never_renders_raw_urls_and_publishes_resolved_names() {
    let playlist = "stream_art_test.m3u";
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        resolver_mock,
        cache,
        ..
    } = mocked_worker("playlist-worker-names");

    mock.set_playlists(vec![
        PlaylistSummary::new(playlist, None::<&str>).expect("summary"),
    ]);
    mock.set_playlist_entries(
        &PlaylistName::new(playlist).expect("name"),
        vec![
            PlaylistEntry::new(STREAM_URL, None::<&str>, None, 0),
            PlaylistEntry::new("http://other.example/stream", None::<&str>, None, 1),
        ],
    );
    resolver_mock.set_station_by_url(
        STREAM_URL,
        StationIdentity {
            display_name: "Radio Paradise".into(),
            image_bytes: None,
            name_source: StationNameSource::RadioBrowser,
        },
    );

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 1,
        name: playlist.into(),
        display_name: "Stream Art Test".into(),
    });
    let published = await_publish(&shared, |u| !u.names.is_empty()).expect("resolved name publish");
    assert_eq!(published.names[0].0, 0);
    assert_eq!(published.names[0].1.as_str(), "Radio Paradise");
    // The merged pending delta still carries the station rows, so the shell
    // never applies a name update against an empty list.
    let (_, stations) = published.stations.expect("station rows kept by the merge");
    assert_eq!(stations.len(), 2);
    assert_eq!(stations[0].name.as_str(), "stream.zeno.fm");
    assert_ne!(
        stations[0].name.as_str(),
        STREAM_URL,
        "raw URLs never render"
    );
    assert_eq!(stations[1].name.as_str(), "other.example");

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_closes_the_browser_only_after_a_successful_play() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        cache,
        ..
    } = mocked_worker("playlist-worker-play-ok");

    mock.set_playlists(vec![
        PlaylistSummary::new(BOLLYWOOD, None::<&str>).expect("summary"),
    ]);
    mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![
            PlaylistEntry::new(STREAM_URL, None::<&str>, None, 0),
            PlaylistEntry::new(STREAM_URL, None::<&str>, None, 1),
        ],
    );

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::PlayStation {
        generation: 3,
        name: BOLLYWOOD.into(),
        index: 1,
    });
    let published = await_publish(&shared, |u| u.close_browser).expect("close publish");
    assert_eq!(published.generation, 3);
    assert_eq!(published.status, BrowseStatus::Idle);
    assert!(published.error_text.is_none());

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_publishes_the_failure_reason_when_play_fails() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        cache,
        ..
    } = mocked_worker("playlist-worker-play-fail");

    mock.inject_fault("MPD connection lost");
    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::PlayStation {
        generation: 4,
        name: BOLLYWOOD.into(),
        index: 0,
    });
    let published = await_publish(&shared, |u| {
        u.status == BrowseStatus::Error && u.error_text.is_some()
    })
    .expect("error publish");
    assert_eq!(published.generation, 4);
    assert!(
        published
            .error_text
            .as_deref()
            .is_some_and(|text| text.contains("MPD connection lost"))
    );
    assert!(
        !published.close_browser,
        "a failed play must not close the UI"
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_reports_an_error_for_a_missing_playlist_and_ignores_bad_names() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        cache,
        _dir,
        ..
    } = mocked_worker("playlist-worker-err");
    mock.set_playlists(vec![]);

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    // Unknown playlist -> the worker surfaces BrowseStatus::Error.
    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 1,
        name: "does-not-exist.m3u".into(),
        display_name: "Does Not Exist".into(),
    });
    let failed = await_publish(&shared, |u| u.status == BrowseStatus::Error)
        .expect("error publish for a missing playlist");
    assert_eq!(failed.generation, 1);

    // An invalid name must not crash the worker: it logs and keeps serving.
    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 2,
        name: "bad/name.m3u".into(),
        display_name: "Bad".into(),
    });
    commands.push(PlaylistCommand::PlayStation {
        generation: 2,
        name: String::new(),
        index: 0,
    });
    commands.push(PlaylistCommand::ListPlaylists { generation: 3 });
    let recovered = await_publish(&shared, |u| u.playlists.is_some() && u.generation == 3)
        .expect("worker keeps processing after invalid input");
    assert_eq!(recovered.status, BrowseStatus::Ready);

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_resolves_thumbnails_from_the_station_cache_hit_path() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        resolver,
        cache,
        _dir,
        mock,
        ..
    } = mocked_worker("playlist-worker-thumb-cache");

    // Pre-warm the cache so the batch takes the cache-hit branch.
    cache
        .put(
            STREAM_URL,
            StationIdentity {
                display_name: "Hits Of Bollywood".into(),
                image_bytes: Some(minimal_png_bytes()),
                name_source: StationNameSource::RadioBrowser,
            },
        )
        .expect("cache put");

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![PlaylistEntry::new(
            STREAM_URL,
            Some("Hits Of Bollywood"),
            None,
            0,
        )],
    );
    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 4,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });

    let published = await_publish(&shared, |u| !u.images.is_empty())
        .expect("thumbnail publish from the cache hit path");
    assert_eq!(published.generation, 4);
    assert_eq!(published.images.len(), 1);
    assert_eq!(
        published.images[0].0, 0,
        "index tracks the row the art belongs to"
    );
    let size = published.images[0].1.size();
    assert!(
        size.width > 0 && size.height > 0,
        "the cached PNG decodes into a pixel buffer"
    );
    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_retries_and_replaces_undecodable_cached_art() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        resolver_mock,
        cache,
        _dir: dir,
    } = mocked_worker("playlist-worker-bad-cache-art");
    let cache_dir = dir.path().to_path_buf();
    let good_png = minimal_png_bytes();

    // A payload can pass the fetch guards but fail decoding. Committing it to
    // the cache would strand the station; the worker must retry the waterfall
    // and replace the blob on success (M-ART-RETRY).
    cache
        .put(
            STREAM_URL,
            StationIdentity {
                display_name: "Hits Of Bollywood".into(),
                image_bytes: Some(b"not a png".to_vec()),
                name_source: StationNameSource::RadioBrowser,
            },
        )
        .expect("bad cache blob seeded");
    resolver_mock.set_station_lookup("Hits Of Bollywood", good_png.clone());

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![PlaylistEntry::new(
            STREAM_URL,
            Some("Hits Of Bollywood"),
            None,
            0,
        )],
    );
    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 9,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });

    let published = await_publish(&shared, |u| !u.images.is_empty())
        .expect("waterfall art after undecodable cache hit");
    let size = published.images[0].1.size();
    assert!(size.width > 0 && size.height > 0, "recovered art decoded");

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");

    let reopened = StationCache::at(cache_dir).expect("reopen cache after worker");
    let cached = reopened.get(STREAM_URL).expect("cache entry survives");
    assert_eq!(
        cached.image_bytes,
        Some(good_png),
        "successful re-resolution replaces the undecodable blob"
    );
}

#[test]
fn worker_persists_a_name_only_identity_when_no_art_resolves() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        resolver_mock,
        cache,
        _dir: dir,
    } = mocked_worker("playlist-worker-name-only");
    let cache_dir = dir.path().to_path_buf();

    resolver_mock.set_station_by_url(
        STREAM_URL,
        StationIdentity {
            display_name: "Offline Radio".into(),
            image_bytes: None,
            name_source: StationNameSource::RadioBrowser,
        },
    );

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![PlaylistEntry::new(
            STREAM_URL,
            Option::<&str>::None,
            None,
            0,
        )],
    );
    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 3,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });

    let published = await_publish(&shared, |u| {
        u.names
            .iter()
            .any(|(_, name)| name.as_str() == "Offline Radio")
    })
    .expect("resolved human name published");
    assert_eq!(published.generation, 3);

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");

    let reopened = StationCache::at(cache_dir).expect("reopen cache after worker");
    let cached = reopened.get(STREAM_URL).expect("name-only entry persisted");
    assert_eq!(cached.display_name.as_ref(), "Offline Radio");
    assert_eq!(cached.image_bytes, None);
    assert_eq!(cached.name_source, StationNameSource::RadioBrowser);
}

#[test]
fn worker_stops_thumbnail_waterfall_promptly_on_shutdown() {
    const STATION: &str = "Shutdown Radio";
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        resolver_mock,
        cache,
        ..
    } = mocked_worker("playlist-worker-shutdown");

    let entries = (0..10)
        .map(|i| PlaylistEntry::new(STREAM_URL, Some(STATION), None, i))
        .collect();
    mock.set_playlist_entries(&PlaylistName::new(BOLLYWOOD).expect("name"), entries);
    resolver_mock.set_station_lookup(STATION, minimal_png_bytes());

    // THUMB_BATCH_SIZE tasks are legitimately in flight. Block those three,
    // then ask the worker to shut down: a fourth gate proves the waterfall
    // did not continue past the bounded batch.
    let mut entered_rx = Vec::new();
    let mut release_tx = Vec::new();
    for _ in 0..4 {
        let (entered_tx, entered_rx_one) = mpsc::channel();
        let (release_tx_one, release_rx) = mpsc::channel();
        resolver_mock.gate_station_lookup(entered_tx, release_rx);
        entered_rx.push(entered_rx_one);
        release_tx.push(release_tx_one);
    }

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 6,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });
    for (idx, rx) in entered_rx.iter().take(3).enumerate() {
        rx.recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|_| panic!("in-flight lookup {idx} reached its gate"));
    }

    running.store(false, Ordering::Relaxed);
    for tx in release_tx.iter().take(3) {
        tx.send(()).expect("release in-flight lookup");
    }

    assert!(
        entered_rx[3]
            .recv_timeout(Duration::from_millis(500))
            .is_err(),
        "shutdown must not spawn the next waterfall entry"
    );

    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        join_worker(Ok(handle), "playlist-browser");
        let _ = done_tx.send(());
    });
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker joins promptly instead of draining the playlist");
}

#[test]
fn worker_aborts_a_superseded_thumbnail_batch_instead_of_waiting() {
    const FIRST: &str = "first.m3u";
    const SECOND: &str = "second.m3u";
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        resolver_mock,
        cache,
        ..
    } = mocked_worker("playlist-worker-abort-batch");

    mock.set_playlist_entries(
        &PlaylistName::new(FIRST).expect("name"),
        vec![PlaylistEntry::new(
            STREAM_URL,
            Some("First Station"),
            None,
            0,
        )],
    );
    mock.set_playlist_entries(
        &PlaylistName::new(SECOND).expect("name"),
        vec![PlaylistEntry::new(
            STREAM_URL,
            Some("Second Station"),
            None,
            0,
        )],
    );
    resolver_mock.set_station_lookup("First Station", minimal_png_bytes());
    resolver_mock.set_station_lookup("Second Station", minimal_png_bytes());

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    resolver_mock.gate_station_lookup(entered_tx, release_rx);
    let release_guard = ReleaseOnDrop(release_tx);

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 1,
        name: FIRST.into(),
        display_name: "First".into(),
    });
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first batch reached the gated art lookup");

    // The first batch is now parked in a slow lookup. The second browse must
    // publish immediately; awaiting the old batch would stall until release.
    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 2,
        name: SECOND.into(),
        display_name: "Second".into(),
    });
    let second = await_publish(&shared, |u| {
        u.generation == 2
            && u.stations
                .as_ref()
                .is_some_and(|(name, _)| name.as_str() == SECOND)
    })
    .expect("second browse published while the first art lookup was still blocked");
    assert_eq!(second.status, BrowseStatus::Ready);

    resolver_mock.clear_station_lookup_gate();
    running.store(false, Ordering::Relaxed);
    drop(release_guard);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_resolves_thumbnails_through_the_resolver_waterfall() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        resolver,
        resolver_mock,
        cache,
        _dir,
        mock,
        ..
    } = mocked_worker("playlist-worker-thumb-resolve");

    resolver_mock.set_station_by_url(
        STREAM_URL,
        StationIdentity {
            display_name: "Hits Of Bollywood".into(),
            image_bytes: None,
            name_source: StationNameSource::RadioBrowser,
        },
    );
    resolver_mock.set_station_lookup("Hits Of Bollywood", minimal_png_bytes());

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![PlaylistEntry::new(
            STREAM_URL,
            Option::<&str>::None,
            None,
            0,
        )],
    );
    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 1,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });

    let published = await_publish(&shared, |u| !u.images.is_empty())
        .expect("thumbnail publish from the resolver waterfall");
    assert_eq!(published.generation, 1);
    assert_eq!(published.images[0].0, 0);
    let size = published.images[0].1.size();
    assert!(
        size.width > 0 && size.height > 0,
        "the resolved logo decodes into a pixel buffer"
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_never_renders_url_shaped_extinf_titles() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        cache,
        _dir,
        ..
    } = mocked_worker("playlist-worker-url-title");

    let name = PlaylistName::new(BOLLYWOOD).expect("name");
    mock.set_playlist_entries(
        &name,
        vec![PlaylistEntry::new(
            STREAM_URL,
            Some("http://stream.example/live"),
            None,
            0,
        )],
    );

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 1,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });
    let opened = await_publish(&shared, |u| u.stations.is_some()).expect("stations publish");
    let (_, stations) = opened.stations.expect("stations");
    assert_eq!(
        stations[0].name.as_str(),
        "stream.zeno.fm",
        "an EXTINF title that is a URL must take the hostname fallback"
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_highlights_the_station_mpd_reports_as_playing() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        cache,
        _dir,
        ..
    } = mocked_worker("playlist-worker-playing-highlight");

    mock.set_track(
        Some(speaker_mpd::MpdTrack {
            file: STREAM_URL.into(),
            title: None,
            artist: None,
            album: None,
            station_name: None,
            duration: None,
        }),
        None,
        None,
    );
    mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![
            PlaylistEntry::new("http://other.example/live", Some("Other"), None, 0),
            PlaylistEntry::new(STREAM_URL, Some("Hits Of Bollywood"), None, 1),
        ],
    );

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 1,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });
    let opened = await_publish(&shared, |u| u.stations.is_some()).expect("stations publish");
    assert_eq!(
        opened.playing,
        Some((BOLLYWOOD.to_string(), 1)),
        "the playing row is discovered from MpdStatus.current_track.file"
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_retries_art_for_a_cached_name_only_station() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        resolver,
        resolver_mock,
        cache,
        _dir,
        mock,
        ..
    } = mocked_worker("playlist-worker-art-retry");

    cache
        .put(
            STREAM_URL,
            StationIdentity {
                display_name: "Hits Of Bollywood".into(),
                image_bytes: None,
                name_source: StationNameSource::RadioBrowser,
            },
        )
        .expect("seed name-only cache entry");
    resolver_mock.set_station_lookup("Hits Of Bollywood", minimal_png_bytes());

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![PlaylistEntry::new(
            STREAM_URL,
            Option::<&str>::None,
            None,
            0,
        )],
    );
    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 1,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });
    let published = await_publish(&shared, |u| !u.images.is_empty())
        .expect("a cached name-only station must retry its logo");
    assert_eq!(published.images[0].0, 0);

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn worker_publishes_the_favicon_resolved_during_identity_lookup() {
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        mock,
        resolver,
        resolver_mock,
        cache,
        _dir,
        ..
    } = mocked_worker("playlist-worker-identity-favicon");

    // Radio-Browser by-URL returns a name AND a favicon in one call; the
    // separate by-name logo lookup has no entry in this scenario.
    resolver_mock.set_station_by_url(
        STREAM_URL,
        StationIdentity {
            display_name: "Hits Of Bollywood".into(),
            image_bytes: Some(minimal_png_bytes()),
            name_source: StationNameSource::RadioBrowser,
        },
    );
    mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![PlaylistEntry::new(STREAM_URL, None::<&str>, None, 0)],
    );

    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 1,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });
    let published = await_publish(&shared, |u| !u.images.is_empty())
        .expect("identity favicon must be published on the first browse");
    assert_eq!(published.images[0].0, 0);

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn a_real_station_favicon_wins_over_the_generic_default_logo() {
    let mut harness = mocked_worker("playlist-worker-favicon-over-default");
    let manifest = speaker_mpd::StationManifest::from_toml_str(
        "default_logo = \"/logos/default.png\"\nenable_station_art_lookup = true\n",
    )
    .expect("manifest");
    let (resolver, resolver_mock) = StreamArtResolver::new_mocked(manifest);
    harness.resolver = resolver;
    harness.resolver_mock = resolver_mock;

    let png = |size: u32, color: [u8; 4]| {
        let img = image::RgbaImage::from_pixel(size, size, image::Rgba(color));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encode png");
        out.into_inner()
    };
    let favicon = png(6, [10, 20, 30, 255]);
    let default_logo = png(2, [200, 100, 50, 255]);
    harness.resolver_mock.set_station_by_url(
        STREAM_URL,
        StationIdentity {
            display_name: "Hits Of Bollywood".into(),
            image_bytes: Some(favicon),
            name_source: StationNameSource::RadioBrowser,
        },
    );
    harness
        .resolver_mock
        .set_local_file("/logos/default.png", default_logo);
    harness.mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![PlaylistEntry::new(
            STREAM_URL,
            Some("Hits Of Bollywood"),
            None,
            0,
        )],
    );

    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        resolver,
        cache,
        _dir,
        ..
    } = harness;
    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    commands.push(PlaylistCommand::OpenPlaylist {
        generation: 1,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    });
    let published = await_publish(&shared, |u| !u.images.is_empty())
        .expect("thumbnail publish from the by-URL favicon");
    let pixel = published.images[0]
        .1
        .as_slice()
        .first()
        .copied()
        .expect("decoded art has pixels");
    assert!(
        pixel.r < 100,
        "the generic default logo must not replace a real station favicon (r = {})",
        pixel.r
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
#[expect(
    clippy::used_underscore_binding,
    reason = "the harness temp dir is underscore-prefixed because most tests only keep it alive"
)]
#[expect(
    clippy::too_many_lines,
    reason = "three browse generations verify display-only fallback caching and later art recovery"
)]
fn generic_default_logo_is_never_persisted_as_station_art() {
    let mut harness = mocked_worker("playlist-worker-no-default-cache");
    let manifest = speaker_mpd::StationManifest::from_toml_str(
        "default_logo = \"/logos/default.png\"\nenable_station_art_lookup = true\n",
    )
    .expect("manifest");
    let (resolver, resolver_mock) = StreamArtResolver::new_mocked(manifest);
    harness.resolver = resolver;
    harness.resolver_mock = resolver_mock;

    let png = |size: u32, color: [u8; 4]| {
        let img = image::RgbaImage::from_pixel(size, size, image::Rgba(color));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encode png");
        out.into_inner()
    };
    harness
        .resolver_mock
        .set_local_file("/logos/default.png", png(2, [200, 100, 50, 255]));
    harness.mock.set_playlist_entries(
        &PlaylistName::new(BOLLYWOOD).expect("name"),
        vec![PlaylistEntry::new(
            STREAM_URL,
            Some("Hits Of Bollywood"),
            None,
            0,
        )],
    );
    let WorkerHarness {
        shared,
        running,
        commands,
        device,
        resolver,
        resolver_mock,
        cache,
        _dir,
        ..
    } = harness;
    let handle = spawn_playlist_worker_with_resources(
        Arc::clone(&shared),
        Arc::clone(&running),
        &commands,
        device,
        resolver,
        cache,
    )
    .expect("spawn playlist worker");

    let open = |generation| PlaylistCommand::OpenPlaylist {
        generation,
        name: BOLLYWOOD.into(),
        display_name: "Bollywood".into(),
    };
    // Reopen the index from disk on each check: the worker owns the live
    // in-memory cache and only serializes committed state to the index file.
    let cached_bytes = || {
        StationCache::at_with_capacity(
            _dir.path(),
            std::num::NonZeroUsize::new(64).expect("64 != 0"),
        )
        .expect("reopen cache index")
        .get(STREAM_URL)
        .and_then(|identity| identity.image_bytes)
    };

    commands.push(open(1));
    let first = await_publish(&shared, |u| u.generation == 1 && !u.images.is_empty())
        .expect("default logo publish on first browse");
    assert!(first.images[0].1.as_slice()[0].r > 150);
    assert!(
        cached_bytes().is_none(),
        "a generic default logo must not be cached as station art"
    );

    commands.push(open(2));
    let second = await_publish(&shared, |u| u.generation == 2 && !u.images.is_empty())
        .expect("default logo publish on cached name-only browse");
    assert!(second.images[0].1.as_slice()[0].r > 150);
    assert!(
        cached_bytes().is_none(),
        "the waterfall must stay retryable instead of freezing the fallback"
    );

    // A favicon that becomes available later must be found by the retry path
    // and persisted as real station art.
    resolver_mock.set_station_by_url(
        STREAM_URL,
        StationIdentity {
            display_name: "Hits Of Bollywood".into(),
            image_bytes: Some(png(6, [10, 20, 30, 255])),
            name_source: StationNameSource::RadioBrowser,
        },
    );
    commands.push(open(3));
    let third = await_publish(&shared, |u| u.generation == 3 && !u.images.is_empty())
        .expect("real favicon publish after it appears");
    assert!(
        third.images[0].1.as_slice()[0].r < 100,
        "the newly available station favicon must replace the generic fallback"
    );
    let mut persisted = false;
    for _ in 0..150 {
        if cached_bytes().is_some() {
            persisted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        persisted,
        "real station art must be cached for later browses"
    );

    running.store(false, Ordering::Relaxed);
    join_worker(Ok(handle), "playlist-browser");
}

#[test]
fn closing_the_browser_invalidates_in_flight_station_publishes() {
    let shell = shell_with_window();
    let queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&queue);
    let w = shell.window();

    w.invoke_open_playlist_browser();
    let generation = w.get_playlist_generation();
    // The user is at level 0 when an in-flight level-1 browse is abandoned.
    w.invoke_close_playlist_browser();

    assert!(!w.get_playlist_browser_is_open());
    assert_eq!(
        w.get_playlist_generation(),
        generation + 1,
        "close must invalidate work started by the abandoned browse"
    );

    shell.apply_playlist(PlaylistSharedUpdate {
        generation: u64::try_from(generation).expect("non-negative generation"),
        stations: Some((BOLLYWOOD.into(), vec![station("Late station", 0)])),
        status: BrowseStatus::Ready,
        ..Default::default()
    });
    assert_eq!(
        w.get_playlist_browser_current_level(),
        PlaylistLevel::Playlists as i32,
        "a late Ready publish must not force the closed overlay back to level 1"
    );
}

#[test]
fn playlist_browser_swallows_taps_and_close_never_opens_brightness_hud() {
    let (shell, window, mut fb) = shell_with_window_and_handle();
    let w = shell.window();

    w.invoke_open_playlist_browser();
    fb.render_frame(&window).expect("render frame");
    assert!(w.get_playlist_browser_is_open());
    assert!(!shell.is_brightness_hud_visible());

    // Tap over TopStatusBar's volume pill (690, 30), source pill (100, 30), and
    // brightness button left edge (735, 32) while the playlist browser is open:
    // all must be swallowed and never fall through to TopStatusBar.
    click(&window, 690.0, 30.0);
    assert!(
        !w.get_volume_hud_visible(),
        "tapping over the volume pill area must not open volume HUD"
    );
    click(&window, 100.0, 30.0);
    assert!(
        !w.get_source_switcher_visible(),
        "tapping over the source pill area must not open source switcher"
    );
    click(&window, 735.0, 32.0);
    assert!(
        !shell.is_brightness_hud_visible(),
        "tapping near the close button must not fall through to the brightness button"
    );
    assert!(w.get_playlist_browser_is_open());

    // Tap the center of the close button (768, 32): must close the playlist
    // browser and must not open the brightness HUD.
    click(&window, 768.0, 32.0);
    fb.render_frame(&window).expect("render frame");
    assert!(
        !w.get_playlist_browser_is_open(),
        "tapping the close button must close the playlist browser"
    );
    assert!(
        !shell.is_brightness_hud_visible(),
        "closing the playlist browser must not open the brightness HUD"
    );

    // Prove (735, 32) actually hits TopStatusBar's brightness button once the
    // playlist browser is closed (so the earlier swallow check is non-vacuous).
    click(&window, 735.0, 32.0);
    assert!(
        shell.is_brightness_hud_visible(),
        "tapping (735, 32) after closing must hit TopStatusBar's brightness button"
    );
}
