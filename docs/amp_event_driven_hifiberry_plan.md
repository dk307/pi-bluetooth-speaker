# Audio Manager Event-Driven Amp Control — `hifiberry-dac` Mode

> **Status:** **Implemented & deployed** (`services/audio-manager/`).
>
> `audio-manager` is the single hardware owner of the Merus MA12070P amplifier
> (I2C-1 `@0x20`, `dtoverlay=hifiberry-dac` → `sndrpihifiberry`) and GPIO14
> (`/ENABLE`), GPIO15 (`/MUTE`), and GPIO23 (`/ERROR`).

## 1. Architecture & D-Bus API (`org.speaker.AudioManager1`)

- **D-Bus interface:** Service `org.speaker.AudioManager`, object `/org/speaker/amp`, interface `org.speaker.AudioManager1`:
  - `SetLevel(percent: y)` — maps `0..100`% via `speaker_hardware::amp::PERCENT_TO_RAW` to MA12070P `0x40` (`168 - raw`, where `raw 0..144` = `-144..0 dB`).
  - `SetMute(muted: b)` — mutes (`0x36` bit 7 + raw `0`) or restores the stored level.
  - `FaultActive: b` (read-only property + `PropertiesChanged`) — `true` while `AmpController` is in `CtrlState::Faulted` or active thermal throttling (`thermal_offset_raw > 0`).
- **Event-driven lifecycle (`dsp_watch.rs` + `rate_watch.rs`):**
  - `rate_watch.rs` monitors `hw:Loopback` ALSA control events (`PCM Slave Active`, `PCM Slave Rate`, `PCM Notify`) and pushes updated `SetConfigJson` to CamillaDSP 5.0.
  - `dsp_watch.rs` subscribes to CamillaDSP `SubscribeState` push events (`StateEvent`) and gates unmute on `amp_controller.rs` PLL lock.
  - `amp_gpio.rs` watches `/ERROR` (GPIO23) via `rppal` interrupt edges in `spawn_blocking` and drives thermal/fault recovery.

## 9. Implementation Status (2026-11-11)

- **Stage A — committed (`35b7b94`):** driver corrections in
  `crates/hardware/src/amp.rs`: VLP volume encoding
  (`0x40` reg = `168 − raw`), `enable_audio_processor()` / `enable_limiter()` /
  `write_limiter_thresholds()`, `0x35` RMW mask preserving bits 7:3,
  `REG_DCU_MON1 = 0x65`, `decode_vlp_raw()` + mock fidelity
  (`mock_i2s_format_reg` / `mock_audio_proc_reg` / `mock_limiter_thresholds_dbfs`).
- **Stage B — committed (`ac4c385`):** Phase 2 implemented in audio-manager:
  - `I2cAmpBackend` over the `AmpDevice` write path; `backend_id()` rename.
  - `amp_gpio.rs`: sole owner of GPIO14 (/ENABLE) / 15 (/MUTE) / 23 (error);
    blocking `poll_interrupt` edge watch in `spawn_blocking` → async mpsc
    (callback returns `false` to stop).
  - `amp_controller.rs`: event-driven state machine — boot wake +
    probe()-equivalent init (standard I2S, VLP, limiter, −15 dBFS) +
    state-file reconcile; bounded one-shot 200 ms PLL handshake (production
    constant unconditional; tests inject short deadlines via the
    parameterized `pll_lock_handshake`); thermal −6 dB throttle; critical
    fault recovery (mute → /ENABLE cycle → full re-init → Muted); tokio
    mutex state mirror; transactional mutation after successful writes.
  - Config: `control_mode` (`"i2c"` default / `"alsa"` legacy), GPIO pins
    (14/15/23 defaults), `safety_tick`.
  - D-Bus: `with_commands()` i2c-mode constructor dispatches through the
    controller loop with oneshot replies; legacy direct path retained.
  - `i2c_mute.rs` deleted; alsa-mode `RealAmpBackend` mutes via `AmpDevice`
    (single implementation of the `0x36` bit 7 RMW).
  - Tests: `tests/amp_controller_integration.rs` (10) +
    `tests/amp_backend_i2c_integration.rs` (7), fully mocked seams; all
    local gates green.
- **Lifecycle & deployment completed:**
  - `dsp_watch.rs` (CamillaDSP `SubscribeState` push) and `rate_watch.rs`
    (`snd-aloop` ctl events) wire production `StreamStarting`/`StreamStopping`
    events directly into `amp_controller.rs`.
  - `baseline/etc/camilladsp/crossover.yml` targets `hw:sndrpihifiberry,0`
    with `silence_timeout_s` configured.

## 10. External Code-Review Audit Fix Record (2026-11-11)

Three-tier audit fix series on top of the Stage B event-driven controller.
Every claim was verified against the authoritative sources
(`ma120x0p.c`/`ma120x0p.h`, MA12070P datasheet v1.1, rppal 0.22.1 source)
before implementation.

### Tier 1 — critical hardware-correctness (commit `0fa555d`)
- `/MUTE` polarity was INVERTED (kernel `mute_stream`: LOW = muted); mock
  now stores the electrical pin level so invocations cannot pass unnoticed.
- Boot now asserts serial mute FIRST (reset defaults are 0 dB unmuted) and
  ALWAYS writes persisted state (a failed telemetry read must never leave
  reset defaults live); kernel-parity `power_up()` (booster GPIO17 HIGH →
  200 ms → `/ENABLE` LOW → 50 ms).
- Edge watch armed the rppal interrupt and takes the `InputPin` out of the
  seam (no deadlock); `SetMute` mirrors GPIO both directions while a stream
  is live; `start_stream` decides from user intent captured BEFORE mutating;
  thermal throttle corrected to attenuation (raw −6, write-time only, no
  ratchet, restored on clear); fault recovery performs a real `/ENABLE`
  reset pulse; critical-first fault priority + `UndervoltagePvdd`; PLL
  clock loss during playback mutes; closed edge channel no longer hot-spins.

### Tier 2 — register-model corrections
- `0x25` `audio_in_mode` is mask `0xE0` (bits 7:5, values 0-5) and requires
  the `audio_in_mode_ext` gate (register `0x27` bit 5) — the old "gain 0-3
  bits 6:5" model was wrong.
- `0x35` `i2s_format` valid set is {0, 1, 4, 5, 6, 7} per datasheet Table
  8-8 (2/3 reserved); kernel-parity limiter timing added (fast attack
  `0x80`, slow release `0x00`) via `configure_limiter_slew`.
- `0x1B` relabeled `REG_PM2_CONFIG` (`usespread_pm2`/`dtsteps_pm2`/
  `baltype_pm2`) — NOT an I2S input-format register; `AudioInConfig`/
  `AudioInputFormat`/`ClockRatio` (modeled on nonexistent fields) replaced
  by `Pm2Config`.
- `0x60` relabeled `REG_DCU_PM_MON` (`dcu_mon0.pm_mon`, read-only
  PM0-PM3 monitor, `PowerModeMon`); the writable preset is `0x1D`
  (`PowerModeProfile`, now 0-5).
- CLI `--set-i2s` rejects reserved 2/3; `--set-gain` replaced by
  `--set-audio-mode <0-5>`; `--set-profile` range 0-5.

## 11. Cross-Check Record & Stream-Lifecycle Producer Plan (2026-11-11, post-§10)

### 11.1 Master volume register direction — final verification

An external review proposal claimed `0xA8` = −144 dB was wrong ("dangerously
inverted"); the counter-claim (`0xA8` = 0 dB) was itself wrong. The
authoritative chain, now triple-confirmed:

- **Silicon/kernel:** `ma120x0p.h` `ma_vol_db_master__reset = 0x18` — the
  chip's `0x40` resets to `0x18`, and the Merus reset default is 0 dB
  (the mute-first boot design depends on this). Therefore **`0x18` (24) =
  0 dB, `0xA8` (168) = −144 dB** (datasheet Table 8-9: `reg = 24 − dB`).
- **Kernel ALSA control:** `SOC_SINGLE_RANGE_TLV(..., 0, 0x18, 0xA8, 1, ...)`
  (invert = 1): ALSA index 0 → `0xA8` (−144 dB), index 144 → `0x18` (0 dB).
  Same convention as the appliance user-scale `raw` (0..144, raw = −dB).
- **Transform:** `reg = 168 − raw`, `dB = raw − 144`. Audited every site —
  applied **exactly once per direction** (write `amp.rs` write_master_volume;
  mock encode/decode round-trip; read decode), and the serial-mute path
  (`0x36` bit 7) touches no volume transform. No double inversion.

Consequence fixes (commit `adfb36a`): `VLP_ZERO_DB_REG` (misnomer — 168
anchors the −144 dB end) renamed `VLP_NEG144_DB_REG` with corrected docs;
`AmpSettings` Display and the amp CLI `master_volume_db` used the inverted
`−raw` dB label (full volume displayed as "−144 dB"); both now use
`dB = raw − 144` with a display-direction regression test.

### 11.2 Kernel-managed stream-transition mute (max98357a) — evaluated, rejected

A proposal to replace `hifiberry-dac` with the upstream `max98357a` codec
driver (kernel-owned `/MUTE` via `sdmode-gpios`) was cross-checked against
upstream `sound/soc/codecs/max98357a.c` and the Pi overlay README:

Verified true: the trigger hook drives `sdmode` HIGH on `TRIGGER_START`
(after `mdelay(sdmode_delay)`) and LOW on `TRIGGER_STOP`/`PAUSE_PUSH`;
polarity coincidentally matches `/MUTE` (LOW = muted); the stock overlay's
`sdmode-pin` parameter exists; `pcm5102a` has no mute GPIO handler.

Rejected for cause:
1. **96 kHz DAI cap** (`SNDRV_PCM_RATE_8000_96000`) — `pcm5102a` supports up
   to 192 kHz; the switch would narrow the pipeline's supported rates.
2. **`pmdown_time` claim false:** the GPIO mute is immediate at
   `TRIGGER_STOP`; the DAPM `SD_MODE` widget only gates `sdmode_switch`
   (re-unmute), so the `pmdown_time=100` tuning proposal changes the wrong
   behavior.
3. **Blind delay instead of PLL gating:** `mdelay(sdmode_delay)` busy-spins
   in atomic trigger context with no `0x7C` `PLL_UNLOCK` check; the bounded
   userspace handshake is strictly safer.
4. **Loss of the out-of-band electrical mute:** the kernel only mutes at
   stream transitions; a mid-stream OCP/thermal fault or wedged I2C bus
   leaves no mute path at all. GPIO `/MUTE` is the only mute that works when
   I2C does not.
5. **Does not remove the lifecycle requirement:** the controller still needs
   stream edges for PLL-loss handling, thermal-throttle restore, fault
   recovery re-arm, and `stream_live` — and with kernel-owned mute those
   events become invisible to userspace, forcing a redesign of the just-
   completed state machine (large blast radius).

Decision: **keep `hifiberry-dac` + full userspace GPIO/register ownership.**

### 11.3 Stream-lifecycle producer — selected design (Phase 4, pending implementation)

The plan's Q3 systemd-unit-watch choice is dead on arrival: `camilladsp.service`
is `Restart=always` and runs from boot; unit state never reflects streams.
The real signal is CamillaDSP's engine `ProcessingState` over WebSocket
(:1234), already decoded by `crates/dsp` (`DspDevice::read_status_async`,
`MockDsp`).

Design — **CamillaDSP engine-state watcher** (new `dsp_watch` module in
audio-manager), amended after the §11.3 design review:
- Poll task (injectable `DspDevice` seam, `new_mocked() -> (Self, Ctrl)`).
- **2-state collapse** — map `ProcessingState` into
  `EmittedLifecycle::{Stopped, Running}` (`Running` = `Running`; everything
  else = `Stopped`) and emit edges of THAT enum only: `Stopped→Running`
  emits `StreamStarting`, `Running→Stopped` emits `StreamStopping`. This
  structurally guarantees `Stalled→Paused→Inactive` (one stop, no
  re-emission) and dedupes across intermediate engine states.
- **Bootstrap:** `current_lifecycle = Stopped` at construction — first-poll
  `Running` is a valid edge (one `StreamStarting`, boot-race solved);
  first-poll `Paused`/`Inactive` emits nothing (stays boot-muted). Tests:
  `first_poll_running_emits_stream_starting_once`,
  `first_poll_paused_then_inactive_emits_nothing`.
- **Stalled debounce:** `Stalled` is capture-side starvation (verified:
  crates/dsp "Stalled (capture device starved)"); a transient BT stall
  would bounce `Stalled→Running` and cause a full mute+handshake dropout.
  Require **2 consecutive `Stopped` polls for `Stalled`-only stops**
  (1-poll confirmation); `Paused`/`Inactive` remain 0-debounce immediate.
- `Unknown`/WS read failure: do NOT mutate `current_lifecycle` — log
  `warn!` with bounded backoff (§4.5 no-flap preserved structurally).
- **Adaptive interval:** 250 ms while Playing (stop edge can arrive), 500 ms
  otherwise; configurable (`dsp_poll_interval_ms`, `dsp_watch_enabled`).
- **Start-direction latency is irrelevant:** BT A2DP + camilladsp pipeline
  startup dominate; +250..500 ms is imperceptible.
- **Stop-direction race (review-corrected):** no poll after `Paused` beats
  BCLK death if camilladsp closes the pcm at the `Paused` transition — the
  1 s PLL tick is a **state-consistency backstop** (mute register, user
  intent), NOT a pop preventer. Pop prevention levers, in priority order:
  1. `silence_timeout` in the camilladsp config — keeps BCLK running with
     digital zeros after the signal drops, giving the watcher's pre-mute a
     guaranteed window (config currently has NO `silence_timeout` set).
  2. **Bench test (Phase 5): does `/ERROR` (GPIO23) assert on
     `PLL_UNLOCK`?** The kernel `ma120x0p_irq_handler` mutes+disables on the
     error-GPIO falling edge without reading registers (suggestive, not
     proof). If the pin does assert on PLL unlock, the already-wired error
     edge watch → PLL-loss mute becomes a µs-class backstop for free. If
     false, rely on lever 1.
  3. Bench question: does a stop without pre-mute audibly pop at all? If
     clean → relax everything.
- `start_stream()`'s bounded PLL handshake remains the authoritative clock
  gate regardless of watcher timeliness.
