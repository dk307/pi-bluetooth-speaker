//! Single-window, single-event-loop application runtime (KMS backend).
//!
//! The DRM/KMS backend allows exactly ONE window and ONE `run_event_loop()`
//! call for the process lifetime,
//! so all screen targets are expressed as phases driven by [`slint::Timer`]s
//! inside one event loop instead of the former sequential render loops:
//!
//! - [`ScreenTarget::Splash`]: standalone [`SplashScreen`]; boot checks drain
//!   on a 16 ms timer and the loop quits when they settle or the deadline
//!   (`preview_secs` / [`daemon::MAX_SPLASH_WAIT`]) expires.
//! - [`ScreenTarget::Shell`]: [`MainWindow`] only; Bluetooth/encoder/preview
//!   timers drive the session until quit.
//! - [`ScreenTarget::Appliance`]: [`MainWindow`] with the boot splash shown as
//!   an in-window overlay (`boot_splash_visible`) while boot checks run, then
//!   the overlay is hidden and the shell timers take over.
//!
//! Tests initialize the hermetic [`super::framebuffer::FramebufferPlatform`]
//! via [`super::framebuffer::Framebuffer::init_platform`] BEFORE calling
//! [`run`]; production relies on the lazily selected `backend-linuxkms`.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Timer, TimerMode};

use crate::config::CoreConfig;
use crate::daemon::{self, BtSharedUpdate, ScreenTarget, ShellInit, report_display};
use crate::ui::theme::ThemePreset;
use crate::ui::{BootCheckLine, BootCheckUpdate, BootProbe, MainWindow};

/// Everything needed to start one UI session.
pub struct RuntimeOptions<'a> {
    /// Screen target selecting the runtime phase flow.
    pub screen: ScreenTarget,
    /// Optional preview duration in seconds bounding the whole session.
    pub preview_secs: Option<u64>,
    /// Navigation dock tab to open on startup (0 to 5).
    pub tab: Option<i32>,
    /// Fully resolved appliance configuration.
    pub config: &'a CoreConfig,
    /// JSON config path wired into the shell's Screen Settings save action.
    pub config_path: Option<&'a Path>,
    /// Boot-check probe (real hardware or scripted for tests).
    pub probe: BootProbe,
    /// `true` for hermetic host sessions: mocked Bluetooth, no system bus,
    /// no rotary encoder. Production always passes `false`.
    pub mocked: bool,
}

impl std::fmt::Debug for RuntimeOptions<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeOptions")
            .field("screen", &self.screen)
            .field("preview_secs", &self.preview_secs)
            .field("tab", &self.tab)
            .field("config", &self.config)
            .field("config_path", &self.config_path)
            .field("probe", &"<BootProbe>")
            .field("mocked", &self.mocked)
            .finish()
    }
}

/// Runs the UI for the requested screen target and returns once the event
/// loop exits (preview expiry, quit request, or last window closed), after
/// all background workers have been joined.
pub fn run(opts: RuntimeOptions<'_>) {
    let RuntimeOptions {
        screen,
        preview_secs,
        tab,
        config,
        config_path,
        probe,
        mocked,
    } = opts;
    tracing::info!(
        screen = ?screen,
        preview_secs = ?preview_secs,
        tab = ?tab,
        config_path = ?config_path,
        mocked,
        "UI runtime starting"
    );
    match screen {
        ScreenTarget::Splash => run_splash(probe, preview_secs, config.theme),
        ScreenTarget::Shell => {
            run_shell(preview_secs, tab, config, config_path, mocked);
        }
        ScreenTarget::Appliance => {
            run_appliance(probe, preview_secs, tab, config, config_path, mocked);
        }
    }
}

/// Requests the active event loop to exit, falling back to the test-harness
/// quit flag when the platform exposes no event-loop proxy.
fn request_quit() {
    if let Err(err) = slint::quit_event_loop() {
        #[cfg(feature = "test-util")]
        {
            tracing::debug!(
                error = %err,
                "quit_event_loop unavailable; signalling test loop directly"
            );
            super::framebuffer::signal_test_loop_quit();
        }
        #[cfg(not(feature = "test-util"))]
        tracing::debug!(error = %err, "quit_event_loop unavailable");
    }
}

/// Runs the Slint event loop once, reporting any platform failure.
fn run_loop(label: &str) {
    if let Err(err) = slint::run_event_loop() {
        report_display(
            tracing::Level::ERROR,
            &format!("{label} event loop failed"),
            &err,
        );
    }
}

/// Hold `"All systems ready"` at `100%` briefly before hiding the splash overlay.
const SPLASH_READY_HOLD: Duration = Duration::from_millis(250);

/// Spawns the `boot-checks` worker, degrading gracefully when the thread
/// cannot be spawned (M-PANIC-IS-STOP): boot checks are skipped with a
/// warning and the appliance still boots.
fn spawn_boot_checks(
    probe: BootProbe,
    cancel: Arc<AtomicBool>,
) -> (
    std::sync::mpsc::Receiver<BootCheckUpdate>,
    Option<std::thread::JoinHandle<()>>,
) {
    let (tx, rx) = std::sync::mpsc::channel::<BootCheckUpdate>();
    let checks = match std::thread::Builder::new()
        .name("boot-checks".into())
        .spawn(move || probe.run_cancellable(&cancel, &mut |update| drop(tx.send(update))))
    {
        Ok(handle) => Some(handle),
        Err(err) => {
            tracing::warn!("Failed to spawn boot-checks worker, skipping checks: {err}");
            None
        }
    };
    (rx, checks)
}

/// Shared state of the boot-check drain timer.
struct BootDrain {
    rx: std::sync::mpsc::Receiver<BootCheckUpdate>,
    checks: Option<std::thread::JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
    checks_done: bool,
    all_passed: bool,
    started: Instant,
    deadline: Duration,
}

impl BootDrain {
    /// Drains pending boot-check updates through `set`; returns
    /// `Some((checks, checks_done, all_ok))` once the boot phase is over (all
    /// checks settled or the deadline expired), taking the worker handle so the
    /// finish path runs exactly once.
    fn poll(
        &mut self,
        set: &mut dyn FnMut(BootCheckLine, f32),
    ) -> Option<(Option<std::thread::JoinHandle<()>>, bool, bool)> {
        let mut all_passed = self.all_passed;
        self.checks_done |= daemon::drain_boot_updates(
            &mut |line, progress| {
                assert!(progress.is_finite(), "boot progress must be finite");
                if !line.running && !line.ok {
                    all_passed = false;
                }
                set(line, progress);
            },
            &self.rx,
        );
        self.all_passed = all_passed;
        let timed_out = self.started.elapsed() >= self.deadline;
        if timed_out && !self.checks_done {
            self.cancel.store(true, Ordering::Relaxed);
        }
        let all_ok = self.checks_done && self.all_passed;
        (self.checks_done || timed_out).then(|| (self.checks.take(), self.checks_done, all_ok))
    }

    /// Abandons a still-running worker after an early loop exit (preview
    /// expiry) so the canonical warning is emitted instead of leaking it.
    fn abandon_leftover(&mut self) {
        if self.checks.is_some() {
            self.cancel.store(true, Ordering::Relaxed);
            daemon::finish_boot_worker(self.checks.take(), false);
        }
    }
}

/// Starts the boot-check drain timer.
///
/// The returned timer handle must be kept alive (dropping a [`Timer`] cancels
/// it) and the returned drain state must be released with
/// [`BootDrain::abandon_leftover`] when the event loop ends, so a still
/// running boot-check worker is abandoned with a warning instead of leaking.
///
/// `apply` publishes each new check line and progress; `settled` runs once when
/// the checks settle (or the deadline expires). The timer stops itself at that
/// point, so the 16 ms drain cadence never outlives the boot phase.
fn start_boot_phase(
    probe: BootProbe,
    deadline: Duration,
    apply: impl Fn(BootCheckLine, f32) + 'static,
    settled: impl FnOnce(bool) + 'static,
) -> (Rc<Timer>, Rc<RefCell<BootDrain>>) {
    let cancel = Arc::new(AtomicBool::new(false));
    let (rx, checks) = spawn_boot_checks(probe, Arc::clone(&cancel));
    let drain = Rc::new(RefCell::new(BootDrain {
        rx,
        checks_done: checks.is_none(),
        all_passed: checks.is_some(),
        checks,
        cancel,
        started: Instant::now(),
        deadline,
    }));

    let drain_state = Rc::clone(&drain);
    let mut settled = Some(settled);
    let timer = Rc::new(Timer::default());
    let timer_weak = Rc::downgrade(&timer);
    timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
        let finished = drain_state
            .borrow_mut()
            .poll(&mut |line, progress| apply(line, progress));
        if let Some((checks, checks_done, all_ok)) = finished {
            daemon::finish_boot_worker(checks, checks_done);
            if let Some(timer) = timer_weak.upgrade() {
                timer.stop();
            }
            if let Some(settled) = settled.take() {
                settled(all_ok);
            }
        }
    });
    (timer, drain)
}

/// Standalone splash preview flow: boot checks drain into the single check
/// line and the loop quits on settle or deadline.
fn run_splash(probe: BootProbe, preview_secs: Option<u64>, theme: Option<ThemePreset>) {
    let Some(splash) = daemon::init_splash_screen(theme) else {
        return;
    };
    let weak_splash = splash.as_weak();
    let deadline = preview_secs.map_or(daemon::MAX_SPLASH_WAIT, Duration::from_secs);
    let (timer, drain) = start_boot_phase(
        probe,
        deadline,
        move |line, progress| {
            if let Some(splash) = weak_splash.upgrade() {
                splash.set_current_check(line);
                splash.set_progress(progress);
            }
        },
        |_| request_quit(),
    );
    let _timer = timer;

    tracing::info!(preview_secs = ?preview_secs, "Splash event loop starting");
    run_loop("Splash");
    drain.borrow_mut().abandon_leftover();
    tracing::info!("Splash event loop finished");
}

/// Background workers and periodic timers for one shell session.
///
/// Held alive across `run_event_loop()`; [`Session::shutdown`] stops the
/// workers after the loop returns.
struct Session {
    bg_running: Arc<AtomicBool>,
    amp_worker: std::io::Result<std::thread::JoinHandle<()>>,
    brightness_worker: std::io::Result<std::thread::JoinHandle<()>>,
    audio_sources_worker: std::io::Result<std::thread::JoinHandle<()>>,
    mpd_worker: std::io::Result<std::thread::JoinHandle<()>>,
    playlist_worker: std::io::Result<std::thread::JoinHandle<()>>,
    bt_worker: Option<std::io::Result<std::thread::JoinHandle<()>>>,
    shell: Rc<crate::ui::AppShell>,
    encoder: Option<speaker_hardware::EncoderDevice>,
    led_ctrl: Rc<RefCell<crate::ui::RotaryLedController>>,
    _sync_timer: Timer,
}

impl Session {
    /// Spawns the Bluetooth/amp workers and starts the shared state-sync +
    /// rotary-encoder poll timer. The `AppShell` stays alive through the `Rc`
    /// clones captured by that timer.
    ///
    /// Mocked sessions spawn the `bt-monitor` worker eagerly from the mock
    /// device; live sessions spawn the `bt-bootstrap` worker, which performs
    /// the blocking `BlueZ` connect and the initial snapshot reads off the
    /// render thread and publishes the results through the shared update
    /// channel.
    #[expect(
        clippy::too_many_lines,
        reason = "Session initialization handles all worker spawning and wiring"
    )]
    fn start(
        init: ShellInit,
        mocked: bool,
        cover_art_cfg: speaker_cover_art::CoverArtConfig,
    ) -> Self {
        let ShellInit {
            shell,
            bt,
            commands,
            amp_commands,
            brightness_commands,
            brightness_auto_enabled,
            brightness_manual_percent,
            device_commands,
        } = init;
        let shell = Rc::new(shell);
        let dsp = if mocked {
            speaker_dsp::DspDevice::new_mocked().0
        } else {
            speaker_dsp::DspDevice::new()
        };
        shell.wire_visualizer(dsp);
        let mpd_commands = crate::ui::MpdCommandQueue::new();
        let source_commands = crate::ui::SourceCommandQueue::new();
        let playlist_commands = crate::ui::PlaylistCommandQueue::new();
        shell.wire_mpd_transport(&mpd_commands);
        shell.wire_source_commands(&source_commands);
        shell.wire_playlist_commands(&playlist_commands);
        let bg_running = Arc::new(AtomicBool::new(true));
        let shared = Arc::new(Mutex::new(BtSharedUpdate::default()));

        let amp_worker =
            daemon::spawn_amp_volume_worker(&shared, &bg_running, &amp_commands, mocked);
        let brightness_worker = daemon::spawn_brightness_worker(
            &shared,
            &bg_running,
            &brightness_commands,
            mocked,
            brightness_auto_enabled,
            brightness_manual_percent,
        );
        let audio_sources_worker = crate::ui::sources_worker::spawn_audio_sources_worker(
            &shared,
            &bg_running,
            &source_commands,
            mocked,
        );
        let shared_station_cache = crate::ui::sources_worker::open_shared_station_cache(mocked);
        let shared_cover_cfg = Arc::new(std::sync::RwLock::new(cover_art_cfg));
        shell.wire_cover_config(Arc::clone(&shared_cover_cfg));
        let cover_resolver = if mocked {
            speaker_cover_art::CoverArtResolver::new_mocked_shared(shared_cover_cfg).0
        } else {
            speaker_cover_art::CoverArtResolver::new(shared_cover_cfg)
        };
        let (mpd_device, mpd_resolver) = if mocked {
            (
                speaker_mpd::MpdDevice::new_mocked().0,
                speaker_mpd::StreamArtResolver::new_mocked(speaker_mpd::StationManifest::default())
                    .0,
            )
        } else {
            let manifest = speaker_mpd::StationManifest::load_or_default(Path::new(
                speaker_mpd::DEFAULT_STATIONS_MANIFEST_PATH,
            ));
            (
                speaker_mpd::MpdDevice::new(),
                speaker_mpd::StreamArtResolver::with_cover_resolver(
                    manifest,
                    cover_resolver.clone(),
                ),
            )
        };
        let mpd_worker = crate::ui::sources_worker::spawn_mpd_monitor_with_cache(
            &shared,
            &bg_running,
            &mpd_commands,
            mpd_device.clone(),
            mpd_resolver.clone(),
            Arc::clone(&shared_station_cache),
        );
        let playlist_worker = crate::ui::sources_worker::spawn_playlist_worker_with_shared_cache(
            Arc::clone(&shared),
            Arc::clone(&bg_running),
            &playlist_commands,
            mpd_device,
            mpd_resolver,
            shared_station_cache,
        );
        // Raised by the bootstrap worker once the `BlueZ` connect succeeded.
        // The transport callbacks are wired on the render thread (the shell is
        // not `Send`), so the sync timer watches this flag.
        let bt_connected = Arc::new(AtomicBool::new(false));
        let bt_worker = Some(bt.as_ref().map_or_else(
            || {
                daemon::spawn_bt_bootstrap_worker_with_cover_resolver(
                    speaker_bluetooth::BluetoothDevice::new_blocking,
                    &shared,
                    &commands,
                    &device_commands,
                    &bg_running,
                    &bt_connected,
                    cover_resolver,
                )
            },
            |device| {
                daemon::spawn_bt_monitor_worker(
                    device,
                    &shared,
                    &commands,
                    &device_commands,
                    &bg_running,
                )
            },
        ));

        // Physical EC12 encoder only exists on the live appliance (mocked
        // sessions must never open GPIO). Hardware GPIO interrupt threads
        // accumulate detents and debounced switch transitions atomically in
        // `SharedEncoderState`, so polling inside the shared sync timer never
        // misses transitions and avoids a second ~16 ms timer beating against
        // the 16.65 ms marquee timer (`AGENTS.md` single-rate timer rule).
        let encoder = if mocked {
            None
        } else {
            match speaker_hardware::EncoderDevice::new() {
                Ok(enc) => Some(enc),
                Err(err) => {
                    report_display(
                        tracing::Level::WARN,
                        "Failed to initialize EC12 rotary encoder for volume control",
                        &err,
                    );
                    None
                }
            }
        };

        let encoder_notify = Arc::new(tokio::sync::Notify::new());
        let led_test_coord = Arc::new(crate::ui::LedTestCoord::new());
        let (diag_cmd_tx, diag_ui_rx) = if mocked {
            crate::ui::spawn_diagnostics_worker(
                Arc::new(diagnostics::MockDiagnosticsBackend::new()),
                Arc::clone(&encoder_notify),
            )
        } else {
            let light_adapter = Arc::new(shell.light_diag_adapter());
            let encoder_adapter = Arc::new(crate::ui::ScreenEncoderAdapter::with_test_coord(
                encoder.clone(),
                Arc::clone(&led_test_coord),
            ));
            crate::ui::spawn_live_diagnostics_worker(
                light_adapter,
                encoder_adapter,
                Arc::clone(&encoder_notify),
            )
        };
        shell.wire_diagnostics(diag_cmd_tx, diag_ui_rx);

        let led_ctrl = Rc::new(RefCell::new(crate::ui::RotaryLedController::new()));
        let sync_timer = Self::spawn_sync_timer(
            &shell,
            &shared,
            &commands,
            &bt_connected,
            encoder.clone(),
            encoder_notify,
            Rc::clone(&led_ctrl),
            led_test_coord,
        );

        Self {
            bg_running,
            amp_worker,
            brightness_worker,
            audio_sources_worker,
            mpd_worker,
            playlist_worker,
            bt_worker,
            shell,
            encoder,
            led_ctrl,
            _sync_timer: sync_timer,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper bundling shared session timer dependencies"
    )]
    fn spawn_sync_timer(
        shell: &Rc<crate::ui::AppShell>,
        shared: &Arc<Mutex<BtSharedUpdate>>,
        commands: &speaker_bluetooth::TransportCommandQueue,
        bt_connected: &Arc<AtomicBool>,
        encoder: Option<speaker_hardware::EncoderDevice>,
        encoder_notify: Arc<tokio::sync::Notify>,
        led_ctrl: Rc<RefCell<crate::ui::RotaryLedController>>,
        led_test_coord: Arc<crate::ui::LedTestCoord>,
    ) -> Timer {
        let sync_timer = Timer::default();
        let shell_sync = Rc::clone(shell);
        let shared = Arc::clone(shared);
        let commands_sync = commands.clone();
        let connected_sync = Arc::clone(bt_connected);
        let transport_wired = Cell::new(false);
        let mut tracker = crate::ui::EncoderVolumeTracker::new();
        let mut warned = false;
        sync_timer.start(TimerMode::Repeated, Duration::from_millis(50), move || {
            let now = Instant::now();
            let mut interacted = false;
            daemon::poll_encoder_input_with_notify(
                encoder.as_ref(),
                &mut tracker,
                &shell_sync,
                &mut warned,
                || {
                    interacted = true;
                    if shell_sync.window().get_diagnostics_open() {
                        encoder_notify.notify_one();
                    }
                },
            );
            if !transport_wired.get() && connected_sync.load(Ordering::Acquire) {
                transport_wired.set(true);
                shell_sync.wire_bluetooth_transport(&commands_sync);
            }
            daemon::apply_shared_bt_state(&shell_sync, &shared);
            if let Some(enc) = encoder.as_ref() {
                let mut ctrl = led_ctrl.borrow_mut();
                if interacted {
                    ctrl.trigger_interaction(now);
                }
                let input = shell_sync
                    .rotary_led_input(led_test_coord.is_active(), led_test_coord.generation());
                ctrl.sync_to_device(&input, enc, now);
            }
            let network_modal_active = shell_sync.window().get_network_open()
                && shell_sync.window().get_network_modal_mode() > 0;
            if shell_sync.window().get_overlay_backdrop_available()
                && !shell_sync.is_volume_hud_active()
                && !shell_sync.is_codec_hud_active()
                && !shell_sync.is_brightness_hud_active()
                && !shell_sync.is_source_switcher_active()
                && !network_modal_active
            {
                shell_sync.set_overlay_backdrop(slint::Image::default());
                tracing::debug!("Cleared overlay backdrop");
            }
        });
        sync_timer
    }

    /// Stops the background workers after the event loop returned, re-raising
    /// any worker panic (M-PANIC-ON-BUG) instead of swallowing it.
    fn shutdown(self) {
        self.bg_running.store(false, Ordering::Relaxed);
        if let Some(enc) = self.encoder.as_ref() {
            self.led_ctrl.borrow_mut().turn_off(enc);
        }
        self.shell.shutdown_visualizer();
        daemon::join_amp_volume_worker(self.amp_worker);
        daemon::join_brightness_worker(self.brightness_worker);
        crate::ui::sources_worker::join_worker(self.audio_sources_worker, "audio-sources");
        crate::ui::sources_worker::join_worker(self.mpd_worker, "mpd-monitor");
        crate::ui::sources_worker::join_worker(self.playlist_worker, "playlist-browser");
        match self.bt_worker {
            Some(Ok(handle)) => {
                if let Err(panic) = handle.join() {
                    std::panic::resume_unwind(panic);
                }
            }
            Some(Err(err)) => {
                report_display(
                    tracing::Level::WARN,
                    "bt-monitor thread could not be started",
                    &err,
                );
            }
            // The Bluetooth worker was never spawned (mocked session without a
            // device): no worker to join.
            None => {}
        }
        tracing::info!("UI session workers stopped");
    }
}

/// Creates the shell main window, reporting a failure to the display log.
fn create_main_window() -> Option<MainWindow> {
    match MainWindow::new() {
        Ok(win) => Some(win),
        Err(err) => {
            report_display(
                tracing::Level::ERROR,
                "Failed to initialize UI Shell MainWindow",
                &err,
            );
            None
        }
    }
}

/// Initializes the shell for `main_window` and shows it.
///
/// Returns `None` when the window could not be shown: the caller must not
/// spawn any worker in that case.
fn init_and_show_shell(
    main_window: MainWindow,
    mocked: bool,
    tab: Option<i32>,
    config: &CoreConfig,
    config_path: Option<&Path>,
) -> Option<ShellInit> {
    let init = daemon::init_shell_with_config(main_window, mocked, tab, config);
    if let Some(path) = config_path {
        init.shell.wire_config(path);
    }
    if let Err(err) = init.shell.window().show() {
        report_display(
            tracing::Level::ERROR,
            "Failed to show UI Shell MainWindow",
            &err,
        );
        return None;
    }
    Some(init)
}

/// Runs the shell session (background workers + event loop) until the preview
/// deadline expires or a quit is requested.
///
/// `after_loop` runs between the event loop returning and the workers being
/// stopped, so a still-running boot-check worker can be abandoned first.
fn run_shell_session(
    init: ShellInit,
    mocked: bool,
    preview_secs: Option<u64>,
    cover_art_cfg: speaker_cover_art::CoverArtConfig,
    phase: &'static str,
    after_loop: impl FnOnce(),
) {
    let session = Session::start(init, mocked, cover_art_cfg);
    if let Some(secs) = preview_secs {
        Timer::single_shot(Duration::from_secs(secs), request_quit);
    }

    tracing::info!(preview_secs = ?preview_secs, phase, "event loop starting");
    run_loop(phase);
    after_loop();
    session.shutdown();
    tracing::info!(phase, "event loop finished");
}

/// Shell-only flow: main window, background workers, sync/encoder timers,
/// optional preview quit.
fn run_shell(
    preview_secs: Option<u64>,
    tab: Option<i32>,
    config: &CoreConfig,
    config_path: Option<&Path>,
    mocked: bool,
) {
    let Some(main_window) = create_main_window() else {
        return;
    };
    let Some(init) = init_and_show_shell(main_window, mocked, tab, config, config_path) else {
        return;
    };
    run_shell_session(
        init,
        mocked,
        preview_secs,
        config.cover_art.to_cover_art_config(),
        "Shell",
        || {},
    );
}

/// Appliance flow: one `MainWindow` whose boot checks render as an in-window
/// overlay (`boot_splash_visible`) until they settle, then the shell session
/// takes over for the rest of the process lifetime.
fn run_appliance(
    probe: BootProbe,
    preview_secs: Option<u64>,
    tab: Option<i32>,
    config: &CoreConfig,
    config_path: Option<&Path>,
    mocked: bool,
) {
    let Some(main_window) = create_main_window() else {
        return;
    };
    main_window.set_boot_splash_visible(true);
    tracing::info!("Boot splash overlay visible; starting boot checks");
    let weak_window = main_window.as_weak();

    let Some(init) = init_and_show_shell(main_window, mocked, tab, config, config_path) else {
        return;
    };

    let deadline = preview_secs.map_or(daemon::MAX_SPLASH_WAIT, Duration::from_secs);
    let (apply_window, settle_window) = (weak_window.clone(), weak_window.clone());
    let (_boot_timer, drain) = start_boot_phase(
        probe,
        deadline,
        move |line, progress| {
            if let Some(window) = apply_window.upgrade() {
                if !line.running && !line.ok && !line.text.is_empty() {
                    window.set_boot_failed(true);
                }
                window.set_boot_current_check(line);
                window.set_boot_progress(progress);
            }
        },
        move |all_ok| {
            if let Some(window) = settle_window.upgrade() {
                window.set_boot_progress(1.0);
                if all_ok {
                    tracing::info!(
                        "All boot checks settled; holding ready state before hiding splash"
                    );
                    window.set_boot_current_check(BootCheckLine {
                        text: slint::SharedString::from("All systems ready"),
                        running: false,
                        ok: true,
                    });
                } else {
                    window.set_boot_failed(true);
                    tracing::warn!(
                        "Boot checks finished with failures or timeout; holding status before hiding splash"
                    );
                }
            }
            Timer::single_shot(SPLASH_READY_HOLD, move || {
                if let Some(window) = settle_window.upgrade() {
                    window.set_boot_splash_visible(false);
                }
                tracing::info!("Boot checks settled; splash overlay hidden");
            });
        },
    );

    run_shell_session(
        init,
        mocked,
        preview_secs,
        config.cover_art.to_cover_art_config(),
        "Appliance",
        || {
            drain.borrow_mut().abandon_leftover();
        },
    );
}
