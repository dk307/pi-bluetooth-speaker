//! Integration tests for the `AmpGpio` error-line edge watch (mock backend).
//!
//! The mock path of `watch_error_edges` is fully host-testable: it polls the
//! in-memory `error_active` flag and fires the edge callback without any
//! physical GPIO hardware.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use audio_manager::amp_gpio::{AmpGpio, test_watch_error_edges};

/// Receives one edge notification within a generous multiple of the mock
/// edge poll interval.
fn next_edge(rx: &mpsc::Receiver<()>) -> bool {
    rx.recv_timeout(Duration::from_secs(3)).is_ok()
}

#[test]
fn mock_edge_watch_fires_on_active_error_line() {
    let (gpio, gpio_mock) = AmpGpio::new_mocked();
    let (tx, rx) = mpsc::channel();
    let done = Arc::new(AtomicBool::new(false));
    let done_watcher = Arc::clone(&done);

    let handle = std::thread::spawn(move || {
        gpio.watch_error_edges(
            move || tx.send(()).is_ok(),
            move || !done_watcher.load(Ordering::SeqCst),
        );
    });

    // Activate the error line: the watcher must report an edge and keep
    // watching while the callback returns `true`.
    gpio_mock.set_error_active(true);
    assert!(next_edge(&rx), "edge notification missing for active error");
    assert!(next_edge(&rx), "watcher must keep firing on repeat polls");

    // Deactivate, then request shutdown: the thread must exit cleanly.
    gpio_mock.set_error_active(false);
    done.store(true, Ordering::SeqCst);
    handle.join().expect("edge watch thread panicked");
}

#[test]
fn mock_edge_watch_exits_promptly_without_edges() {
    let (gpio, _gpio_mock) = AmpGpio::new_mocked();
    let done = Arc::new(AtomicBool::new(false));
    let done_watcher = Arc::clone(&done);

    let handle = std::thread::spawn(move || {
        gpio.watch_error_edges(|| true, move || !done_watcher.load(Ordering::SeqCst));
    });

    done.store(true, Ordering::SeqCst);
    handle.join().expect("edge watch thread panicked");
}

#[test]
fn mock_edge_watch_stops_when_callback_declines() {
    let (gpio, gpio_mock) = AmpGpio::new_mocked();

    // Returning `false` from the edge callback (channel closed, controller
    // loop ended) must terminate the watch even while the error stays
    // active and shutdown was not requested.
    let handle = std::thread::spawn(move || gpio.watch_error_edges(|| false, || true));
    gpio_mock.set_error_active(true);
    handle.join().expect("edge watch thread panicked");
}

#[test]
fn mock_gpio_wake_calls() {
    let (gpio, gpio_mock) = AmpGpio::new_mocked();
    assert_eq!(gpio_mock.wake_calls(), 0);
    gpio.wake().unwrap();
    assert_eq!(gpio_mock.wake_calls(), 1);
    gpio.wake().unwrap();
    assert_eq!(gpio_mock.wake_calls(), 2);
}

#[test]
fn mock_gpio_reset_calls() {
    let (gpio, gpio_mock) = AmpGpio::new_mocked();
    assert_eq!(gpio_mock.reset_calls(), 0);
    gpio.reset().unwrap();
    assert_eq!(gpio_mock.reset_calls(), 1);
    gpio.reset().unwrap();
    assert_eq!(gpio_mock.reset_calls(), 2);
}

#[test]
fn mock_gpio_power_up_calls() {
    let (gpio, gpio_mock) = AmpGpio::new_mocked();
    assert_eq!(gpio_mock.power_up_calls(), 0);
    gpio.power_up().unwrap();
    assert_eq!(gpio_mock.power_up_calls(), 1);
    gpio.power_up().unwrap();
    assert_eq!(gpio_mock.power_up_calls(), 2);
}

#[test]
fn mock_gpio_mute_pin_state() {
    let (gpio, gpio_mock) = AmpGpio::new_mocked();
    assert!(
        gpio_mock.mute_pin_low(),
        "mock must mirror open(): /MUTE is driven LOW at claim time"
    );
    gpio.set_hardware_mute(false).unwrap();
    assert!(!gpio_mock.mute_pin_low());
    gpio.set_hardware_mute(true).unwrap();
    assert!(gpio_mock.mute_pin_low());
}

#[test]
fn mock_gpio_booster_state() {
    let (gpio, gpio_mock) = AmpGpio::new_mocked();
    assert!(!gpio_mock.booster_on());
    gpio.power_up().unwrap();
    assert!(gpio_mock.booster_on());
    gpio.reset().unwrap();
    // The hardware reset branches never touch the booster line, so the mock
    // must preserve its state too (CodeRabbit mock-fidelity fix).
    assert!(gpio_mock.booster_on());
}

#[test]
fn mock_gpio_amp_awake_state() {
    let (gpio, gpio_mock) = AmpGpio::new_mocked();
    assert!(!gpio_mock.amp_awake(), "mock starts in reset (asleep)");
    gpio.wake().unwrap();
    assert!(gpio_mock.amp_awake());
    gpio.reset().unwrap();
    // reset() performs a full reset cycle (HIGH pulse then LOW), which
    // wakes the amp per hardware behavior.
    assert!(gpio_mock.amp_awake());
    // To get back to asleep, we need another reset or explicit sleep.
    // For test purposes, we verify the cycle completed.
    gpio.reset().unwrap();
    assert!(gpio_mock.amp_awake());
}

#[test]
fn mock_gpio_mute_calls() {
    let (gpio, gpio_mock) = AmpGpio::new_mocked();
    assert_eq!(gpio_mock.mute_calls(), 0);
    gpio.set_hardware_mute(true).unwrap();
    assert_eq!(gpio_mock.mute_calls(), 1);
    gpio.set_hardware_mute(false).unwrap();
    assert_eq!(gpio_mock.mute_calls(), 2);
}

#[test]
fn mock_gpio_reset_hook() {
    let (gpio, gpio_mock) = AmpGpio::new_mocked();
    let hook_called = Arc::new(AtomicBool::new(false));
    let hook_called_clone = Arc::clone(&hook_called);

    gpio_mock.set_reset_hook(Some(Arc::new(move || {
        hook_called_clone.store(true, Ordering::SeqCst);
    })));

    gpio.reset().unwrap();
    assert!(hook_called.load(Ordering::SeqCst));

    hook_called.store(false, Ordering::SeqCst);
    gpio_mock.set_reset_hook(None);
    gpio.reset().unwrap();
    assert!(!hook_called.load(Ordering::SeqCst));
}

/// Drives the hardware watch loop over scripted poll outcomes and returns
/// `(polls_made, edges_fired, backoff_sleeps)`. Exhausted scripts stop the
/// loop (edge decisions and `keep_going` default to `false`, an exhausted
/// poll script yields an error the shutdown check then exits on).
fn run_scripted_watch(
    polls: Vec<Result<Option<()>, String>>,
    keep_going: &[bool],
    edge_decisions: &[bool],
) -> (usize, usize, Vec<Duration>) {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    let polls_left = Arc::new(Mutex::new(polls.into_iter().collect::<VecDeque<_>>()));
    let keep_left = Arc::new(Mutex::new(
        keep_going.iter().copied().collect::<VecDeque<_>>(),
    ));
    let decisions_left = Arc::new(Mutex::new(
        edge_decisions.iter().copied().collect::<VecDeque<_>>(),
    ));
    let polls_made = Arc::new(AtomicUsize::new(0));
    let edges = Arc::new(AtomicUsize::new(0));
    let sleeps = Arc::new(Mutex::new(Vec::new()));

    let (polls_made_c, polls_left_c) = (Arc::clone(&polls_made), Arc::clone(&polls_left));
    let (edges_c, decisions_c) = (Arc::clone(&edges), Arc::clone(&decisions_left));
    let (keep_c, sleeps_c) = (Arc::clone(&keep_left), Arc::clone(&sleeps));
    test_watch_error_edges(
        move || {
            polls_made_c.fetch_add(1, Ordering::SeqCst);
            polls_left_c
                .lock()
                .expect("poll script poisoned")
                .pop_front()
                .unwrap_or_else(|| Err("script exhausted".to_string()))
        },
        move || {
            edges_c.fetch_add(1, Ordering::SeqCst);
            decisions_c
                .lock()
                .expect("decision script poisoned")
                .pop_front()
                .unwrap_or(false)
        },
        move || {
            keep_c
                .lock()
                .expect("keep-going script poisoned")
                .pop_front()
                .unwrap_or(false)
        },
        move |duration| {
            sleeps_c
                .lock()
                .expect("sleep recorder poisoned")
                .push(duration);
        },
    );
    (
        polls_made.load(Ordering::SeqCst),
        edges.load(Ordering::SeqCst),
        sleeps.lock().expect("sleep recorder poisoned").clone(),
    )
}

#[test]
fn hardware_watch_loop_exits_when_callback_declines() {
    let outcome = run_scripted_watch(vec![Ok(Some(())), Ok(Some(()))], &[], &[false]);
    assert_eq!(outcome, (1, 1, Vec::new()));
}

#[test]
fn hardware_watch_loop_cycles_timeouts_until_stop() {
    let outcome = run_scripted_watch(
        vec![Ok(None), Ok(None), Ok(None)],
        &[true, true, false],
        &[],
    );
    assert_eq!(outcome, (3, 0, Vec::new()));
}

#[test]
fn hardware_watch_loop_backs_off_on_poll_error_then_edges() {
    let outcome = run_scripted_watch(
        vec![Err("poll failed".to_string()), Ok(Some(()))],
        &[true],
        &[false],
    );
    assert_eq!(outcome, (2, 1, vec![Duration::from_millis(500)]));
}

#[test]
fn hardware_watch_loop_stops_on_error_without_backoff_when_shutdown() {
    let outcome = run_scripted_watch(vec![Err("poll failed".to_string())], &[false], &[]);
    assert_eq!(outcome, (1, 0, Vec::new()));
}

#[test]
fn hardware_watch_loop_continues_after_edge_until_timeout_stop() {
    let outcome = run_scripted_watch(vec![Ok(Some(())), Ok(None)], &[false], &[true]);
    assert_eq!(outcome, (2, 1, Vec::new()));
}
