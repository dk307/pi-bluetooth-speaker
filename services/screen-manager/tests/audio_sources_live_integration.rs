#![cfg(feature = "ui")]
//! Dedicated live-bus integration test for the `org.speaker.AudioSources1`
//! worker in `sources_worker`.
//!
//! This binary contains a single test because the production worker connects
//! with `zbus::Connection::system()`: the test points that at a private
//! `dbus-daemon` via `DBUS_SYSTEM_BUS_ADDRESS`, which must never race sibling
//! tests (the same reason the pairing-agent system-bus tests live in their
//! own binary). The fake `org.speaker.AudioManager` service is served on the
//! same private bus, so the real proxy, property, signal, timeout, and
//! command paths run exactly as in production.

mod common;

use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use common::poll_until;
use screen_manager::daemon::BtSharedUpdate;
use screen_manager::ui::sources_worker::{join_worker, spawn_audio_sources_worker};
use screen_manager::ui::{
    AudioSourcesState, SOURCE_ID_BLUETOOTH, SOURCE_ID_MPD, SourceCommand, SourceCommandQueue,
};
use speaker_common::diag::spawn_private_bus;
use zbus::blocking::Proxy;

type RawSourceTuple = (String, String, String, u8, u32, bool);

#[derive(Clone)]
struct FakeState {
    active: String,
    pinned: String,
    sources: Vec<RawSourceTuple>,
}

struct FakeSources {
    state: Arc<Mutex<FakeState>>,
    calls: Arc<Mutex<Vec<String>>>,
    fail_next_command: Arc<AtomicBool>,
    fail_reads: Arc<AtomicBool>,
    /// Counts property-read attempts (failing ones included), giving tests a
    /// marker that the worker's refresh actually ran instead of sleeping
    /// blindly. Only genuine worker reads are counted: the fake's invalidating
    /// signals never invoke a getter (see the interface impl).
    read_attempts: Arc<AtomicUsize>,
    /// Counts confirmed `ActiveSource` read failures returned by
    /// `fail_read_if_armed`, distinct from `read_attempts` on other getters.
    failed_reads: Arc<AtomicUsize>,
}

impl FakeSources {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeState {
                active: SOURCE_ID_BLUETOOTH.to_string(),
                pinned: String::new(),
                sources: vec![
                    (
                        SOURCE_ID_BLUETOOTH.to_string(),
                        "Bluetooth".to_string(),
                        "idle".to_string(),
                        1,
                        48_000,
                        true,
                    ),
                    (
                        SOURCE_ID_MPD.to_string(),
                        "Music Player".to_string(),
                        "idle".to_string(),
                        2,
                        44_100,
                        false,
                    ),
                ],
            })),
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_next_command: Arc::new(AtomicBool::new(false)),
            fail_reads: Arc::new(AtomicBool::new(false)),
            read_attempts: Arc::new(AtomicUsize::new(0)),
            failed_reads: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn record(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    fn set_active(&self, id: &str) -> bool {
        let mut state = self.state.lock().unwrap();
        if !state.sources.iter().any(|source| source.0 == id) {
            return false;
        }
        state.active = id.to_string();
        for source in &mut state.sources {
            source.5 = source.0 == id;
        }
        true
    }

    fn fail_read_if_armed(&self) -> Result<(), zbus::fdo::Error> {
        if self.fail_reads.load(Ordering::Relaxed) {
            self.failed_reads.fetch_add(1, Ordering::Relaxed);
            Err(zbus::fdo::Error::Failed(
                "injected property read failure".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn fail_if_armed(&self) -> Result<(), zbus::fdo::Error> {
        if self.fail_next_command.swap(false, Ordering::Relaxed) {
            Err(zbus::fdo::Error::Failed(
                "injected source command failure".into(),
            ))
        } else {
            Ok(())
        }
    }
}

// `emits_changed_signal = "invalidates"` is load-bearing for the marker
// discipline below: an invalidating signal carries no value, so (a) emitting
// it never calls a getter — `read_attempts` counts only genuine worker reads,
// never the test's own trigger calls — and (b) the worker proxy's zbus cache
// entry is dropped, forcing the signal-triggered refresh to make a real
// `Get` call. With value-carrying signals the cache would serve the refresh
// locally and an armed read failure would never reach the getter at all.
#[zbus::interface(name = "org.speaker.AudioSources1")]
impl FakeSources {
    #[zbus(property(emits_changed_signal = "invalidates"))]
    fn active_source(&self) -> Result<String, zbus::fdo::Error> {
        self.read_attempts.fetch_add(1, Ordering::Relaxed);
        self.fail_read_if_armed()?;
        Ok(self.state.lock().unwrap().active.clone())
    }

    #[zbus(property(emits_changed_signal = "invalidates"))]
    fn pinned_source(&self) -> String {
        self.read_attempts.fetch_add(1, Ordering::Relaxed);
        self.state.lock().unwrap().pinned.clone()
    }

    #[zbus(property(emits_changed_signal = "invalidates"))]
    fn sources(&self) -> Vec<RawSourceTuple> {
        self.read_attempts.fetch_add(1, Ordering::Relaxed);
        self.state.lock().unwrap().sources.clone()
    }

    async fn select_source(
        &self,
        id: String,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> Result<(), zbus::fdo::Error> {
        self.record(format!("SelectSource:{id}"));
        self.fail_if_armed()?;
        if !self.set_active(&id) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "unknown source {id}"
            )));
        }
        Self::active_source_invalidate(self, &emitter).await?;
        Self::sources_invalidate(self, &emitter).await?;
        Ok(())
    }

    async fn pin_source(
        &self,
        pin: String,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> Result<(), zbus::fdo::Error> {
        self.record(format!("PinSource:{pin}"));
        self.fail_if_armed()?;
        self.state.lock().unwrap().pinned = pin;
        Self::pinned_source_invalidate(self, &emitter).await?;
        Ok(())
    }

    /// Test-only hook: mutate like an external routing change and emit the
    /// same `PropertiesChanged` signal the real service emits.
    async fn simulate_external_select(
        &self,
        id: String,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> Result<(), zbus::fdo::Error> {
        self.record(format!("SimulateExternalSelect:{id}"));
        if !self.set_active(&id) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "unknown source {id}"
            )));
        }
        Self::active_source_invalidate(self, &emitter).await?;
        Self::sources_invalidate(self, &emitter).await?;
        Ok(())
    }

    /// Test-only hook: fail the next screen-initiated command once.
    fn set_fail_next_command(&self, enabled: bool) {
        self.fail_next_command.store(enabled, Ordering::Relaxed);
    }
}

/// Serializes every reader/writer of `DBUS_SYSTEM_BUS_ADDRESS` in this binary.
///
/// The binary deliberately runs exactly one test (see the module docs) so no
/// two tests race on the process-wide environment variable; the guard is held
/// for that test's whole lifetime, from before the first `set_bus_env` until
/// after `clear_bus_env`. A `PrivateBusGuard` cannot replace it because it
/// ties restore to bus spawn, while this test must clear and later re-set the
/// variable mid-test around its two worker phases.
static ENV_GUARD: Mutex<()> = Mutex::new(());

fn lock_env() -> std::sync::MutexGuard<'static, ()> {
    ENV_GUARD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Host-provided `DBUS_SYSTEM_BUS_ADDRESS` captured before the first
/// mutation, so `clear_bus_env` restores it instead of deleting the variable.
static ORIGINAL_BUS_ADDRESS: OnceLock<Option<OsString>> = OnceLock::new();

fn capture_original_bus_env() {
    let _ = ORIGINAL_BUS_ADDRESS.get_or_init(|| std::env::var_os("DBUS_SYSTEM_BUS_ADDRESS"));
}

fn set_bus_env(address: &str) {
    capture_original_bus_env();
    // SAFETY: mutation is not made safe by an absence of other threads — the
    // zbus runtime workers backing `_server`/`fake_conn` stay alive for the
    // whole test and can read the environment when sending. It is safe here
    // because every mutation point is quiescent with respect to D-Bus
    // traffic: each prior blocking call has synchronously returned (its env
    // reads happen-before this mutation), the invalid-bus worker is joined
    // before the switch to the real bus, and the test thread inside
    // `set_var` is the only thread originating traffic, so no send is in
    // flight. The single-test binary additionally means no sibling test
    // thread reads the variable concurrently.
    unsafe { std::env::set_var("DBUS_SYSTEM_BUS_ADDRESS", address) };
}

fn clear_bus_env() {
    match ORIGINAL_BUS_ADDRESS.get() {
        Some(Some(original)) => {
            // SAFETY: same quiescence invariant as `set_bus_env`; called after
            // both audio-source workers have joined.
            unsafe { std::env::set_var("DBUS_SYSTEM_BUS_ADDRESS", original) };
        }
        _ => {
            // SAFETY: same quiescence invariant as `set_bus_env`; called after
            // both audio-source workers have joined.
            unsafe { std::env::remove_var("DBUS_SYSTEM_BUS_ADDRESS") };
        }
    }
}

fn current_snapshot(shared: &Arc<Mutex<BtSharedUpdate>>) -> Option<AudioSourcesState> {
    shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .audio_sources
        .clone()
}

fn wait_for_snapshot(
    shared: &Arc<Mutex<BtSharedUpdate>>,
    description: &str,
    predicate: impl Fn(&AudioSourcesState) -> bool,
) -> AudioSourcesState {
    wait_for_snapshot_deadline(shared, description, Duration::from_secs(3), predicate)
}

/// Waits up to `timeout` for `predicate` to hold over the published snapshot.
///
/// A caller whose snapshot only arrives after a slow production interval
/// (e.g. the 5 s fallback poll) passes a deadline covering that interval
/// instead of sleeping blindly first, so a delayed worker tick can never
/// race the assertion on a loaded runner.
fn wait_for_snapshot_deadline(
    shared: &Arc<Mutex<BtSharedUpdate>>,
    description: &str,
    timeout: Duration,
    predicate: impl Fn(&AudioSourcesState) -> bool,
) -> AudioSourcesState {
    let mut found = None;
    assert!(
        poll_until(timeout, || {
            if let Some(snapshot) = current_snapshot(shared)
                && predicate(&snapshot)
            {
                found = Some(snapshot);
                return true;
            }
            false
        }),
        "timed out waiting for audio-sources snapshot: {description}"
    );
    found.expect("poll_until succeeds only after the probe captured a snapshot")
}

fn wait_for_call_count(calls: &Arc<Mutex<Vec<String>>>, minimum: usize) {
    assert!(
        poll_until(Duration::from_secs(3), || {
            calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
                >= minimum
        }),
        "timed out waiting for fake AudioSources1 call count >= {minimum}"
    );
}

fn active_is(expected: &str) -> impl Fn(&AudioSourcesState) -> bool {
    move |snapshot| snapshot.active_source.as_deref() == Some(expected)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "single phased live-bus scenario; splitting would scatter the env/worker lifecycle"
)]
fn live_audio_sources_worker_publishes_commands_signals_and_errors() {
    let _env_guard = lock_env();
    let (_daemon, address) = spawn_private_bus();

    let fake = FakeSources::new();
    let calls = Arc::clone(&fake.calls);
    let fail_reads = Arc::clone(&fake.fail_reads);
    let read_attempts = Arc::clone(&fake.read_attempts);
    let failed_reads = Arc::clone(&fake.failed_reads);
    let _server = zbus::blocking::connection::Builder::address(address.as_str())
        .unwrap()
        .name("org.speaker.AudioManager")
        .unwrap()
        .serve_at("/org/speaker/sources", fake)
        .unwrap()
        .build()
        .unwrap();

    let fake_conn = zbus::blocking::connection::Builder::address(address.as_str())
        .unwrap()
        .build()
        .unwrap();
    let fake_proxy = Proxy::new_owned(
        fake_conn,
        "org.speaker.AudioManager",
        "/org/speaker/sources",
        "org.speaker.AudioSources1",
    )
    .unwrap();

    // Phase 1: an unreachable system bus must retry with backoff and publish
    // nothing, rather than exiting or fabricating state.
    set_bus_env("unix:path=/tmp/speaker-nonexistent-bus-socket");
    let bad_shared = Arc::new(Mutex::new(BtSharedUpdate::default()));
    let bad_running = Arc::new(AtomicBool::new(true));
    let bad_commands = SourceCommandQueue::new();
    let bad_handle = spawn_audio_sources_worker(&bad_shared, &bad_running, &bad_commands, false);
    std::thread::sleep(Duration::from_millis(250));
    assert!(current_snapshot(&bad_shared).is_none());
    bad_running.store(false, Ordering::Relaxed);
    join_worker(bad_handle, "audio-sources");

    // Phase 2: the real private bus. Initial property reads fail, so the worker
    // rebuilds the proxy with backoff and publishes nothing; the fallback poll
    // timer is only created after initial success. Once reads recover, the
    // reconnect/initial-snapshot path must publish without any command or
    // signal.
    fail_reads.store(true, Ordering::Relaxed);
    set_bus_env(&address);
    let shared = Arc::new(Mutex::new(BtSharedUpdate::default()));
    let running = Arc::new(AtomicBool::new(true));
    let commands = SourceCommandQueue::new();
    let handle = spawn_audio_sources_worker(&shared, &running, &commands, false);

    assert!(
        poll_until(Duration::from_secs(3), || failed_reads
            .load(Ordering::Relaxed)
            >= 1),
        "timed out waiting for initial failing ActiveSource read"
    );
    assert!(current_snapshot(&shared).is_none());
    fail_reads.store(false, Ordering::Relaxed);

    // The snapshot only appears on the worker's next 5 s fallback poll tick;
    // wait on the predicate with a deadline covering that interval rather
    // than sleeping blindly and racing a delayed tick.
    let initial = wait_for_snapshot_deadline(
        &shared,
        "initial snapshot",
        Duration::from_secs(10),
        active_is(SOURCE_ID_BLUETOOTH),
    );
    assert_eq!(initial.pinned_source, None);
    assert_eq!(initial.sources.len(), 2);
    assert_eq!(
        initial
            .sources
            .iter()
            .find(|source| source.id.as_ref() == SOURCE_ID_MPD)
            .map(|source| source.is_active),
        Some(false)
    );

    // Phase 3: queued commands reach the real D-Bus methods and the worker
    // refreshes its published snapshot afterwards.
    commands.push(SourceCommand::SelectSource(SOURCE_ID_MPD.into()));
    commands.push(SourceCommand::PinSource(Some(SOURCE_ID_MPD.into())));
    let commanded = wait_for_snapshot(&shared, "commanded snapshot", |snapshot| {
        snapshot.active_source.as_deref() == Some(SOURCE_ID_MPD)
            && snapshot.pinned_source.as_deref() == Some(SOURCE_ID_MPD)
    });
    assert_eq!(commanded.sources.len(), 2);
    let recorded = calls.lock().unwrap().clone();
    assert!(recorded.contains(&format!("SelectSource:{SOURCE_ID_MPD}")));
    assert!(recorded.contains(&format!("PinSource:{SOURCE_ID_MPD}")));

    // Phase 4: an external routing change arrives only as a signal; the
    // worker must re-read properties and publish the new active source.
    // First, a signal whose property re-read fails must leave the last good
    // snapshot published (stale beats fabricated) and mark the state dirty.
    // The failure is scoped to `ActiveSource` (the first property the worker
    // re-reads). The trigger re-announces the current active source via
    // `SimulateExternalSelect`: with the fake's invalidating signals, that
    // drops the worker cache entries so the refresh makes a genuine `Get`
    // that actually fails (see the `emits_changed_signal` note on the fake).
    fail_reads.store(true, Ordering::Relaxed);
    let failed_before_signal = failed_reads.load(Ordering::Relaxed);
    // Poll on the fake's confirmed `ActiveSource` failure marker instead of a
    // fixed sleep: it fires only after `fail_read_if_armed` actually fails an
    // `ActiveSource` read during the signal-triggered refresh, so the stale
    // assertion below cannot race a slow worker tick or clear the fault early.
    // The trigger is re-fired each probe because a signal emitted before the
    // `PropertiesChanged` subscription is armed would otherwise be lost;
    // re-firing is idempotent (the same active source is re-selected and
    // re-announced) and every attempt keeps reads failing, so no publish can
    // occur.
    assert!(
        poll_until(Duration::from_secs(3), || {
            fake_proxy
                .call::<_, _, ()>("SimulateExternalSelect", &(SOURCE_ID_MPD,))
                .unwrap();
            failed_reads.load(Ordering::Relaxed) > failed_before_signal
        }),
        "timed out waiting for the worker to attempt the failing re-read"
    );
    let stale = current_snapshot(&shared).expect("last good snapshot remains published");
    assert_eq!(stale, commanded);

    fail_reads.store(false, Ordering::Relaxed);
    // Re-fire the external-change signal until the worker publishes it: a
    // one-shot signal emitted before the `PropertiesChanged` subscription is
    // armed would be lost and fail the run on a loaded runner. Re-firing is
    // idempotent (the same external state is re-selected and re-announced).
    assert!(
        poll_until(Duration::from_secs(3), || {
            fake_proxy
                .call::<_, _, ()>("SimulateExternalSelect", &(SOURCE_ID_BLUETOOTH,))
                .unwrap();
            current_snapshot(&shared).is_some_and(|snapshot| {
                snapshot.active_source.as_deref() == Some(SOURCE_ID_BLUETOOTH)
            })
        }),
        "timed out waiting for signal-driven snapshot"
    );

    // Phase 5: a failed D-Bus command is logged and followed by a refresh,
    // but must not fabricate the requested state.
    fake_proxy
        .call::<_, _, ()>("SetFailNextCommand", &(true,))
        .unwrap();
    let calls_before_failure = calls.lock().unwrap().len();
    let attempts_before_failure = read_attempts.load(Ordering::Relaxed);
    commands.push(SourceCommand::SelectSource(SOURCE_ID_MPD.into()));
    wait_for_call_count(&calls, calls_before_failure + 1);
    assert!(
        poll_until(Duration::from_secs(3), || read_attempts
            .load(Ordering::Relaxed)
            >= attempts_before_failure + 3),
        "timed out waiting for post-error snapshot refresh"
    );
    let after_failure = current_snapshot(&shared).expect("snapshot remains published");
    assert_eq!(
        after_failure.active_source.as_deref(),
        Some(SOURCE_ID_BLUETOOTH)
    );

    // Phase 6: clearing the pin sends the empty-string form and publishes the
    // cleared state.
    commands.push(SourceCommand::PinSource(None));
    wait_for_snapshot(&shared, "cleared pin snapshot", |snapshot| {
        snapshot.pinned_source.is_none()
    });

    running.store(false, Ordering::Relaxed);
    join_worker(handle, "audio-sources");

    // Phase 7: a fresh worker with healthy reads publishes via the immediate
    // initial-snapshot path (not the fallback poll) on the same bus.
    let fresh_shared = Arc::new(Mutex::new(BtSharedUpdate::default()));
    let fresh_running = Arc::new(AtomicBool::new(true));
    let fresh_commands = SourceCommandQueue::new();
    let fresh_handle =
        spawn_audio_sources_worker(&fresh_shared, &fresh_running, &fresh_commands, false);
    let fresh_initial = wait_for_snapshot(
        &fresh_shared,
        "fresh worker initial snapshot",
        active_is(SOURCE_ID_BLUETOOTH),
    );
    assert_eq!(fresh_initial.pinned_source, None);
    assert_eq!(fresh_initial.sources.len(), 2);

    fresh_running.store(false, Ordering::Relaxed);
    join_worker(fresh_handle, "audio-sources");
    clear_bus_env();
}
