#![cfg(feature = "ui")]
//! Integration tests for the source-switcher row action buttons.
//!
//! The Music Player row launches the MPD playlist browser and the Bluetooth
//! row opens the devices screen, both through the same trailing
//! `OutlineIconButton` pattern used by Now Playing. These tests drive the
//! real Slint `MainWindow` through the hermetic offscreen platform so the
//! row's press target cannot shadow the trailing buttons.

use std::rc::Rc;
use std::time::Duration;

use screen_manager::ui::{
    AppShell, AudioSourceEntry, AudioSourcesState, Framebuffer, MainWindow, PlaylistCommand,
    PlaylistCommandQueue, SOURCE_ID_BLUETOOTH, SOURCE_ID_MPD, SourceCommand, SourceCommandQueue,
};
use slint::ComponentHandle;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{PointerEventButton, WindowEvent};

fn setup() -> (AppShell, Rc<MinimalSoftwareWindow>) {
    let fb = Framebuffer::new_mocked().0;
    let window = fb.init_platform().expect("platform init");
    let shell = AppShell::new(MainWindow::new().expect("MainWindow"));
    shell.window().show().expect("show");
    shell.apply_audio_sources(&sample_sources());
    (shell, window)
}

fn sample_sources() -> AudioSourcesState {
    AudioSourcesState {
        active_source: Some(SOURCE_ID_BLUETOOTH.into()),
        pinned_source: None,
        sources: vec![
            AudioSourceEntry {
                id: SOURCE_ID_BLUETOOTH.into(),
                display_name: "Bluetooth".into(),
                state: "idle".into(),
                sample_rate_hz: 0,
                is_active: true,
            },
            AudioSourceEntry {
                id: SOURCE_ID_MPD.into(),
                display_name: "Music Player".into(),
                state: "idle".into(),
                sample_rate_hz: 0,
                is_active: false,
            },
        ],
    }
}

/// Advances Slint timers/animations so the switcher fade-in finishes and its
/// overlay is actually hit-testable before dispatching pointer events.
fn settle() {
    for _ in 0..40 {
        slint::platform::update_timers_and_animations();
        std::thread::sleep(Duration::from_millis(10));
    }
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

/// Logical center of the trailing action button in the Music Player row. The
/// card is 440px wide and centered; each row is 64px tall with its action
/// button inset by `padding_16` from the card's right edge.
const ROW_BUTTON_X: f32 = 578.0;
const BLUETOOTH_ROW_BUTTON_Y: f32 = 223.0;
const MUSIC_PLAYER_ROW_BUTTON_Y: f32 = 297.0;

#[test]
fn music_player_row_launches_the_playlist_browser() {
    let (shell, window) = setup();
    let queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&queue);
    let source_queue = SourceCommandQueue::new();
    shell.wire_source_commands(&source_queue);

    shell.window().invoke_show_source_switcher();
    settle();
    window.draw_if_needed(|_| {});
    assert!(shell.window().get_source_switcher_visible());

    click(&window, ROW_BUTTON_X, MUSIC_PLAYER_ROW_BUTTON_Y);

    let w = shell.window();
    assert!(
        w.get_playlist_browser_is_open(),
        "the Music Player row button opens the playlist browser"
    );
    assert!(
        !w.get_source_switcher_visible(),
        "opening the browser dismisses the source switcher"
    );
    assert_eq!(w.get_playlist_browser_current_level(), 0);
    assert!(
        queue
            .drain()
            .iter()
            .any(|cmd| matches!(cmd, PlaylistCommand::ListPlaylists { .. })),
        "the real Rust playlist handler is reached through the row button"
    );
    assert!(
        source_queue.drain().is_empty(),
        "the playlist button must not select the source"
    );
}

#[test]
fn row_label_tap_still_selects_the_source() {
    // The row-wide press target now sits behind its content so the trailing
    // button receives its own taps; taps on the labels must keep selecting.
    let (shell, window) = setup();
    let source_queue = SourceCommandQueue::new();
    shell.wire_source_commands(&source_queue);
    let playlist_queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&playlist_queue);

    shell.window().invoke_show_source_switcher();
    settle();
    window.draw_if_needed(|_| {});

    click(&window, 340.0, MUSIC_PLAYER_ROW_BUTTON_Y);

    assert_eq!(
        source_queue.drain(),
        vec![SourceCommand::SelectSource(SOURCE_ID_MPD.into())]
    );
    assert!(!shell.window().get_source_switcher_visible());
    assert!(
        !shell.window().get_playlist_browser_is_open(),
        "a row tap must not trigger the trailing playlist button"
    );
}

#[test]
fn bluetooth_row_launches_the_devices_screen() {
    let (shell, window) = setup();
    let source_queue = SourceCommandQueue::new();
    shell.wire_source_commands(&source_queue);

    shell.window().invoke_show_source_switcher();
    settle();
    window.draw_if_needed(|_| {});
    assert!(shell.window().get_source_switcher_visible());

    click(&window, ROW_BUTTON_X, BLUETOOTH_ROW_BUTTON_Y);

    let w = shell.window();
    assert!(
        w.get_bt_devices_open(),
        "the Bluetooth row button opens the devices screen"
    );
    assert!(
        !w.get_source_switcher_visible(),
        "opening the devices screen dismisses the source switcher"
    );
    assert!(
        source_queue.drain().is_empty(),
        "the devices button must not select the source"
    );
}

#[test]
fn music_player_title_tap_opens_the_playlist_browser() {
    let (shell, window) = setup();
    let queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&queue);
    shell.window().set_active_source_id(SOURCE_ID_MPD.into());
    window.draw_if_needed(|_| {});

    // The center title follows the active music player into its playlists.
    click(&window, 400.0, 30.0);
    let w = shell.window();
    assert!(
        w.get_playlist_browser_is_open(),
        "the MPD title opens the playlist browser"
    );
    assert!(!w.get_source_switcher_visible());
    assert!(!w.get_bt_devices_open());
    assert!(
        queue
            .drain()
            .iter()
            .any(|cmd| matches!(cmd, PlaylistCommand::ListPlaylists { .. })),
        "the real playlist handler is reached from the title tap"
    );

    // The left source pill remains the source-switcher entry point.
    shell.window().invoke_close_playlist_browser();
    click(&window, 100.0, 30.0);
    assert!(
        shell.window().get_source_switcher_visible(),
        "the source pill still opens the switcher for the music player"
    );
}

/// Center of the Now Playing source-action button, anchored to the right edge
/// of the 360px cover-art column (`padding_24` + 360 + `spacing_16` + half of
/// the 56px button) and to the bottom action row (`padding_24` from the bottom
/// of the 420px viewport below the 60px status bar).
const PLAYER_ACTION_BUTTON_X: f32 = 422.0;
const PLAYER_ACTION_BUTTON_Y: f32 = 432.0;

/// Tapping the playlist button on the inactive Music Player row opens the
/// playlist browser WITHOUT switching the active source. This is intentional:
/// the button is a contextual action for the MPD source, not a source selector.
/// The row label remains the only way to change the active source from the
/// switcher overlay.
#[test]
fn music_player_row_playlist_button_does_not_switch_source() {
    let (shell, window) = setup();
    let playlist_queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&playlist_queue);
    let source_queue = SourceCommandQueue::new();
    shell.wire_source_commands(&source_queue);

    // Start with Bluetooth active; open the switcher.
    shell.window().invoke_show_source_switcher();
    settle();
    window.draw_if_needed(|_| {});
    assert!(shell.window().get_source_switcher_visible());
    assert_eq!(shell.window().get_active_source_id().as_str(), "bluetooth");

    // Tap the playlist button on the inactive Music Player row.
    click(&window, ROW_BUTTON_X, MUSIC_PLAYER_ROW_BUTTON_Y);

    let w = shell.window();
    assert!(
        w.get_playlist_browser_is_open(),
        "the playlist browser opens"
    );
    assert!(
        !w.get_source_switcher_visible(),
        "opening the browser dismisses the switcher"
    );
    assert!(
        source_queue.drain().is_empty(),
        "the playlist button must NOT select the source"
    );
    assert_eq!(
        w.get_active_source_id().as_str(),
        "bluetooth",
        "active source must remain Bluetooth"
    );
}

#[test]
fn player_bluetooth_button_opens_the_devices_screen() {
    let (shell, window) = setup();
    shell
        .window()
        .set_active_source_id(SOURCE_ID_BLUETOOTH.into());
    window.draw_if_needed(|_| {});

    click(&window, PLAYER_ACTION_BUTTON_X, PLAYER_ACTION_BUTTON_Y);

    let w = shell.window();
    assert!(
        w.get_bt_devices_open(),
        "the Now Playing Bluetooth button opens the devices screen"
    );
    assert!(!w.get_source_switcher_visible());
}

#[test]
fn player_playlist_button_stays_hidden_for_bluetooth() {
    // The two source actions share one slot; only the active source's button
    // may respond. A Bluetooth tap must not open the MPD playlist browser.
    let (shell, window) = setup();
    let queue = PlaylistCommandQueue::new();
    shell.wire_playlist_commands(&queue);
    shell
        .window()
        .set_active_source_id(SOURCE_ID_BLUETOOTH.into());
    window.draw_if_needed(|_| {});

    click(&window, PLAYER_ACTION_BUTTON_X, PLAYER_ACTION_BUTTON_Y);

    assert!(!shell.window().get_playlist_browser_is_open());
    assert!(queue.drain().is_empty());
}
