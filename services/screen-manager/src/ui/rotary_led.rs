//! State-driven RGB LED policy and controller for the EC12 rotary encoder.
//!
//! Translates live appliance state (amplifier fault, boot progress, mute,
//! Bluetooth pairing/connection, active audio source, playback state, network
//! connectivity, and rotary interaction feedback) into discrete [`RgbColor`]
//! solid or blink patterns on the EC12 common-anode LED ring.

use std::time::{Duration, Instant};

use speaker_hardware::{EncoderDevice, RgbColor};

use super::now_playing::MediaSourceKind;

/// Half-period for fast red blink during an active amplifier fault.
pub const AMP_FAULT_HALF_PERIOD: Duration = Duration::from_millis(200);

/// Half-period for slow white blink while the boot splash is active.
pub const BOOT_HALF_PERIOD: Duration = Duration::from_millis(500);

/// Half-period for fast blue blink during Bluetooth pairing or discovery.
pub const BT_PAIRING_HALF_PERIOD: Duration = Duration::from_millis(250);

/// Half-period for slow idle/waiting or network-warning blink.
pub const IDLE_SLOW_HALF_PERIOD: Duration = Duration::from_millis(1000);

/// Duration of the brief white confirmation pulse on rotary turn or press.
pub const INTERACTION_FLASH_DURATION: Duration = Duration::from_millis(250);

/// Point-in-time appliance status snapshot evaluated by [`resolve_pattern`].
#[expect(
    clippy::struct_excessive_bools,
    reason = "flat point-in-time status snapshot evaluated by resolve_pattern"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotaryLedInput {
    /// User setting (`Rotary LED` toggle in Screen Settings).
    pub enabled: bool,
    /// `true` while Diagnostics is running an exclusive R-G-B sweep test.
    pub test_in_progress: bool,
    /// Monotonic generation bumped when a Diagnostics LED test finishes so
    /// [`RotaryLedController`] invalidates its latched color even if the test
    /// completed between two 50 ms ticks.
    pub test_generation: u64,
    /// `true` when `audio-manager` reports an active amplifier fault or thermal throttle.
    pub amp_fault: bool,
    /// `true` while the boot splash overlay is visible.
    pub booting: bool,
    /// `true` if a boot probe failed before the splash closed.
    pub boot_failed: bool,
    /// `true` when the amplifier is muted.
    pub muted: bool,
    /// `true` while Bluetooth pairing or device discovery is active.
    pub bt_pairing: bool,
    /// `true` when a Bluetooth peer is currently connected.
    pub bt_connected: bool,
    /// Currently selected audio source.
    pub active_source: MediaSourceKind,
    /// `true` when the active source is playing audio.
    pub playing: bool,
    /// Network connectivity (`None` until the first `NetworkManager` snapshot arrives).
    pub network_connected: Option<bool>,
}

impl Default for RotaryLedInput {
    fn default() -> Self {
        Self {
            enabled: true,
            test_in_progress: false,
            test_generation: 0,
            amp_fault: false,
            booting: false,
            boot_failed: false,
            muted: false,
            bt_pairing: false,
            bt_connected: false,
            active_source: MediaSourceKind::Bluetooth,
            playing: false,
            network_connected: None,
        }
    }
}

/// Visual pattern resolved for the rotary encoder RGB LED ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedPattern {
    /// Continuous single color.
    Solid(RgbColor),
    /// Alternating two-color blink with symmetric `half_period` phases.
    Blink {
        /// Color shown on even phases (`phase % 2 == 0`).
        on: RgbColor,
        /// Color shown on odd phases (`phase % 2 == 1`).
        off: RgbColor,
        /// Duration of each half-cycle.
        half_period: Duration,
    },
}

impl LedPattern {
    /// Evaluates the color at `elapsed` time since the pattern started.
    #[must_use]
    pub fn color_at(self, elapsed: Duration) -> RgbColor {
        match self {
            Self::Solid(color) => color,
            Self::Blink {
                on,
                off,
                half_period,
            } => {
                let period_ns = half_period.as_nanos();
                if period_ns == 0 {
                    return on;
                }
                let phase = elapsed.as_nanos() / period_ns;
                if phase.is_multiple_of(2) { on } else { off }
            }
        }
    }
}

/// Resolves the highest-priority steady/blink [`LedPattern`] for `input`.
///
/// Diagnostics test yielding and transient rotary interaction flashes are
/// handled by [`RotaryLedController`].
#[must_use]
pub fn resolve_pattern(input: &RotaryLedInput) -> LedPattern {
    if !input.enabled {
        return LedPattern::Solid(RgbColor::OFF);
    }

    if input.amp_fault {
        return LedPattern::Blink {
            on: RgbColor::RED,
            off: RgbColor::OFF,
            half_period: AMP_FAULT_HALF_PERIOD,
        };
    }

    if input.booting {
        return if input.boot_failed {
            LedPattern::Solid(RgbColor::YELLOW)
        } else {
            LedPattern::Blink {
                on: RgbColor::WHITE,
                off: RgbColor::OFF,
                half_period: BOOT_HALF_PERIOD,
            }
        };
    }

    if input.muted {
        return LedPattern::Solid(RgbColor::RED);
    }

    if input.bt_pairing {
        return LedPattern::Blink {
            on: RgbColor::BLUE,
            off: RgbColor::OFF,
            half_period: BT_PAIRING_HALF_PERIOD,
        };
    }

    // Warn on lost network when MPD (network streaming) is active or the
    // appliance is idle, without overriding active local BT/USB playback.
    if input.network_connected == Some(false)
        && (input.active_source == MediaSourceKind::Mpd || !input.playing)
    {
        return LedPattern::Blink {
            on: RgbColor::YELLOW,
            off: RgbColor::OFF,
            half_period: IDLE_SLOW_HALF_PERIOD,
        };
    }

    match input.active_source {
        MediaSourceKind::Bluetooth => {
            if input.playing {
                LedPattern::Solid(RgbColor::BLUE)
            } else if input.bt_connected {
                LedPattern::Solid(RgbColor::CYAN)
            } else {
                LedPattern::Blink {
                    on: RgbColor::BLUE,
                    off: RgbColor::OFF,
                    half_period: IDLE_SLOW_HALF_PERIOD,
                }
            }
        }
        MediaSourceKind::Mpd => {
            if input.playing {
                LedPattern::Solid(RgbColor::GREEN)
            } else {
                LedPattern::Blink {
                    on: RgbColor::GREEN,
                    off: RgbColor::OFF,
                    half_period: IDLE_SLOW_HALF_PERIOD,
                }
            }
        }
        MediaSourceKind::UsbAudio => {
            if input.playing {
                LedPattern::Solid(RgbColor::MAGENTA)
            } else {
                LedPattern::Blink {
                    on: RgbColor::MAGENTA,
                    off: RgbColor::OFF,
                    half_period: IDLE_SLOW_HALF_PERIOD,
                }
            }
        }
        MediaSourceKind::Other(_) => {
            if input.playing {
                LedPattern::Solid(RgbColor::WHITE)
            } else {
                LedPattern::Solid(RgbColor::OFF)
            }
        }
    }
}

/// Stateful controller that drives [`EncoderDevice::set_leds`] only on color changes.
#[derive(Debug, Default)]
pub struct RotaryLedController {
    interaction_until: Option<Instant>,
    active_pattern: Option<LedPattern>,
    pattern_since: Option<Instant>,
    last_written: Option<RgbColor>,
    last_test_generation: u64,
    write_warned: bool,
}

impl RotaryLedController {
    /// Creates a new controller with no latched color or active timers.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            interaction_until: None,
            active_pattern: None,
            pattern_since: None,
            last_written: None,
            last_test_generation: 0,
            write_warned: false,
        }
    }

    /// Triggers or extends the brief white rotary interaction flash at `now`.
    pub fn trigger_interaction(&mut self, now: Instant) {
        self.interaction_until = Some(now + INTERACTION_FLASH_DURATION);
    }

    /// Computes the next [`RgbColor`] to write at `now`, returning `None` when
    /// the Diagnostics test owns the LED or the color has not changed.
    pub fn evaluate(&mut self, input: &RotaryLedInput, now: Instant) -> Option<RgbColor> {
        if input.test_generation != self.last_test_generation {
            self.last_written = None;
            self.last_test_generation = input.test_generation;
        }
        if input.test_in_progress {
            // Force a fresh status write as soon as the diagnostics sweep finishes.
            self.interaction_until = None;
            self.last_written = None;
            return None;
        }

        if !input.enabled {
            self.interaction_until = None;
            self.active_pattern = None;
            self.pattern_since = None;
            return self.commit_if_changed(RgbColor::OFF);
        }

        if input.amp_fault
            || input.booting
            || self.interaction_until.is_some_and(|until| now >= until)
        {
            self.interaction_until = None;
        }

        if self.interaction_until.is_some() {
            return self.commit_if_changed(RgbColor::WHITE);
        }

        let pattern = resolve_pattern(input);
        if self.active_pattern != Some(pattern) {
            self.active_pattern = Some(pattern);
            // If the LED is already showing the blink's `on` color (e.g.
            // Playing -> Paused/Idle on the same source), start in the `off`
            // phase so the blink is immediately visible instead of waiting a
            // full half-period.
            let start_off = matches!(
                pattern,
                LedPattern::Blink { on, .. } if self.last_written == Some(on)
            );
            self.pattern_since = match (start_off, pattern) {
                (true, LedPattern::Blink { half_period, .. }) => {
                    now.checked_sub(half_period).or(Some(now))
                }
                _ => Some(now),
            };
        }
        let elapsed = self
            .pattern_since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        let color = pattern.color_at(elapsed);
        self.commit_if_changed(color)
    }

    /// Evaluates `input` at `now` and updates `encoder` if the color changed.
    ///
    /// Hardware write failures from `encoder.set_leds` are logged (warn once,
    /// debug on repeats) and clear the latched color so the next tick retries.
    pub fn sync_to_device(
        &mut self,
        input: &RotaryLedInput,
        encoder: &EncoderDevice,
        now: Instant,
    ) {
        let Some(color) = self.evaluate(input, now) else {
            return;
        };
        match encoder.set_leds(color) {
            Ok(()) => {
                self.write_warned = false;
            }
            Err(err) => {
                // Clear latched color so the next tick retries the hardware write.
                self.last_written = None;
                if self.write_warned {
                    tracing::debug!(error = %err.summary(), ?color, "Rotary LED update failed (repeating)");
                } else {
                    tracing::warn!(error = %err.summary(), ?color, "Rotary LED update failed");
                    self.write_warned = true;
                }
            }
        }
    }

    /// Powers off the rotary LED ring cleanly during daemon shutdown.
    ///
    /// Hardware write failures are logged at `debug` level and clear the
    /// latched color so a subsequent call retries.
    pub fn turn_off(&mut self, encoder: &EncoderDevice) {
        self.interaction_until = None;
        self.active_pattern = None;
        self.pattern_since = None;
        // Always write OFF at shutdown; diagnostics or external writes may have changed the LED.
        if let Err(err) = encoder.set_leds(RgbColor::OFF) {
            tracing::debug!(error = %err.summary(), "Failed to turn off rotary LED on shutdown");
            self.last_written = None;
        } else {
            self.last_written = Some(RgbColor::OFF);
        }
    }

    fn commit_if_changed(&mut self, color: RgbColor) -> Option<RgbColor> {
        if self.last_written == Some(color) {
            None
        } else {
            self.last_written = Some(color);
            Some(color)
        }
    }
}
