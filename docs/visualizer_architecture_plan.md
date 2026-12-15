# Real-Time Audio Visualizer Architecture & Implementation Plan

**Status:** Implemented (`LiquidHalo`, `NebulaRing`, `CircularBars`, `SilkWave`, `NorthernAurora`, `SpectrumBars`, `LedMatrix`)  
**Target Platform:** Raspberry Pi 4 Model B (BCM2711 / Cortex-A72 / VideoCore VI `V3D 4.2`, OpenGL ES 3.1, Slint `1.19.0` `renderer-skia-opengl` + `backend-linuxkms`)

---

## 1. Current Baseline (Implemented)

Full-screen (`800×480`) real-time audio visualizer in `speaker-dsp` and `screen-manager` driven by CamillaDSP 5.0 native `SubscribeSpectrum` WebSocket streaming:

- **Current Modes:**
  1. **Circular Bars (`RadialFft`)** — 48-bar 4-quadrant butterfly radial FFT around central circular album cover art (`r_inner = 122 px`, `max_bar_len = 102 px`, `r_outer = 224 px`), rendered at native `456×456` on Pi 4 via an OpenGL ES 3.1 ping-pong `GL_RGBA8` FBO shader (`services/screen-manager/src/visualizer/radial_gpu.rs` via `set_rendering_notifier` + `BorrowedOpenGLTextureBuilder`), with `228×228` CPU `SharedPixelBuffer` fallback (`radial_render.rs`) for offscreen tests.
  2. **Spectrum Bars (`LinearSpectrum`)** — Redesigned from legacy 24-band Slint rectangles + `spectrum-led-mask.png` to a single-pass `752×424` GLES 3.1 FBO shader (`linear_gpu.rs`, with `376×212` half-res FBO for `Aurora`) and `376×212` column-major `SharedPixelBuffer` CPU fallback (`linear_render.rs`), supporting `SilkWave`, `Pillars`, `Aurora`, and procedural `LedMatrix` styles, `CenterBass`/`ClassicLR` layouts, `Reflex`/`Symmetric`/`Grounded` horizons, `65%` world / `35%` bar-relative hybrid gradients with `15%` horizontal treble tint, and 5 curated presets (`Liquid Horizon`, `Northern Aurora`, `Luminous Pillars`, `Center Pulse`, `Studio LED`).
- **Navigation & Lifecycle:**
  - Launched from Now Playing cover-art button or **Auto-Start Visualizer** timer (`1..=60 s`, default `5 s`).
  - **Tap anywhere** to return to the previous tab; **Left / Right swipe** cycles between active visualizer modes.
  - **Event-driven resubscribe (`SubscribeState`):** Resubscribes automatically on `Running` / `Paused`, emits silent frames while stopped, and sends `StopSubscription` immediately on close (zero idle overhead).
  - **Pi 4 UI Optimizations:** Pauses `bg_column` and `NowPlayingView` animations while open; caches static cover-art hub and backdrop in GPU FBOs.

---

## 2. Phase 2 Redesign: Multi-Visualizer Fork & Organic Radial Engine

### 2.1 Root Causes Addressed
1. **Uneven ERB Bin Pooling & Fixed dBFS Window (`dsp_math.rs`):** `max()` across 20 sub-bass bins vs. 3 treble bins adds `+3.63 dB` artificial bass skew; fixed `-60..0 dBFS` flattens loud mixes and leaves quiet acoustic tracks barely moving.
2. **UI Deadband & Smoothness (`visualizer_bridge.rs`):** Uses `0.002` deadband for radial modes and `0.001` (`0.42 px` at `424 px`) for `LinearSpectrum`, bypassing the deadband during continuous motion (`rotation`, `idle_mix`, `beat_pulse`, `Aura`/`Aurora`, or active `peak_alphas` fade).
3. **Rigid Motion & Jitter (`dsp_math.rs`, `worker.rs`):** Uniform `15 ms / 180 ms` exponential decay and 40 Hz zero-order-hold (ZOH) steps produce mechanical motion.
4. **Desaturated M3 Dark-Theme Accents (`theme_engine.rs`):** Material 3 `SchemeTonalSpot` clamps dark-mode `secondary` to OKLCH chroma `~0.037` (near-gray), washing out the radial ring next to rich album art.
5. **Coarse 4-Quadrant Interleaving & Hard Spokes (`radial_gpu.rs`):** Even/odd butterfly skips 2 ERB bands per spoke with no curves, glow, or ambient motion.

### 2.2 New Visualizer Roster (`VisualizerMode`, Default = `Liquid Halo`)

All radial visualizers share **one** single-pass GLES 3.1 FBO shader (`radial_gpu.rs`, full-screen `800×480`) and **one** `400×240` 1D-Polar-Profile LUT CPU fallback (`radial_render.rs`), while all linear visualizers share **one** single-pass GLES 3.1 FBO shader (`linear_gpu.rs`, `752×424` / `376×212` for `Aurora`) and **one** `376×212` column-major CPU fallback (`linear_render.rs`), sharing a single Slint `set_rendering_notifier` callback in `visualizer_bridge.rs`.

| Mode | Variant | Config Slug | Display Name | Default Style & Character |
|---|---|---|---|---|
| `0` *(default)* | `LiquidHalo` | `"liquid_halo"` | `"Liquid Halo"` | Dual-layer periodic Catmull-Rom silk ribbon + slower translucent echo bloom, `Mirror2`, `3°/s` drift, Normal AGC, parabolic gravity, `idle_breath` |
| `1` | `NebulaRing` | `"nebula_ring"` | `"Nebula Ring"` | Soft radial corona density + harmonic ripple bleeding across `800×480`, `Lotus3`, `5°/s` drift, Gentle AGC, high smoothness & glow |
| `2` | `CircularBars` | `"circular_bars"` *(alias `"radial_fft"`)* | `"Circular Bars"` | Unified 48-spoke radial bars with `Bar Shape` (`Classic` rounded bars vs `Organic Petals` capsule SDF + `smin` fillets), `Peak Markers`, `Mirror2` |
| `3` | `SilkWave` | `"silk_wave"` | `"Silk Wave"` | Dual-layer Catmull-Rom mountain wave (`CenterBass`, `28%` `Reflex`, `Normal` AGC, `idle_breath`) |
| `4` | `NorthernAurora` | `"northern_aurora"` | `"Northern Aurora"` | Ambient vertical aurora light curtains (`CenterBass`, `Symmetric`, `Lazy` AGC, high smoothness & glow) |
| `5` | `SpectrumBars` | `"spectrum_bars"` *(alias `"linear_spectrum"`)* | `"Spectrum Bars"` | Rounded 2D SDF capsule pillars (`ClassicLR`, `22%` `Reflex`, `GravityEmber` peaks) |
| `6` | `LedMatrix` | `"led_matrix"` | `"LED Matrix"` | Aligned procedural LED matrix (`ClassicLR`, `Grounded`, `Lazy` AGC, `FadeCap` peaks, `8 px` pitch, reference grid) |

### 2.3 Five-Layer Pipeline Architecture (Radial & Linear Modes)
1. **Adaptive Signal Conditioning (`dsp_math.rs`):**
   - Hybrid `65% RMS + 35% Peak` per-band pooling; configurable spectral tilt (default `+4.25 dB/oct`, `0.0..=6.0`).
   - Squelch-gated dual-envelope `AdaptiveWindowAgc` (`AgcMode`: `Normal`, `Vivid`, `Lazy`, `Off`): `90th/20th` percentiles, `-66 dBFS` silence gate, fast ceiling attack (`0.12 s`) / slow release (`2.2 s`), floor tracker (`1.5 s`), `[26, 44] dB` clamped span, `0.82` `tanh` soft-knee, `γ = 1.15`.
2. **Decoupled 60 Hz Organic Physics (`worker.rs`, `dsp_math.rs`):**
   - Keep `CamillaDSP` at `40 Hz` (`25 ms`) by default while supporting `30 Hz` (`30 ms`) or `60 Hz` (`16 ms`) UI ticks via `Visualizer Frame Rate` with 1-frame linear target interpolation across all 4 modes.
   - Frequency-dependent exponential attack (`14 ms` bass → `8 ms` treble) + parabolic gravity falloff (`g = 3.0 → 7.0/s²`, drag `1.2`), slower `echo_bars[24]` (`2.2×` slower decay), 5-tap Gaussian / Monstercat (`m = 1.5`) spatial smoothing, low-mid (`b = 0..5`) log-spectral-flux `beat_pulse`, `0.25 Hz` `idle_mix` breathing, and gravity-driven peak embers (`350 ms` hold, `g = 2.6 s^-2`, `750 ms` age fade + `0.03` bar-proximity `peak_alphas[24]` fade).
3. **OKLCH Color Pipeline & Deadband Tuning (`palette.rs`, `visualizer_bridge.rs`):**
   - CPU-side hue-preserving OKLCH remapping (`L = 0.44 → 0.64 → 0.74 → 0.82`, monochrome guard `C > 0.015`, 16-step sRGB gamut binary search) + pre-baked 64-entry Oklab gradient LUT (`60%` bar-relative / `40%` world-space for radial; `65%` world-space / `35%` bar-relative + `15%` horizontal treble tint for linear).
   - Diff `0.002` against `last_rendered_*` for radial modes and `0.001` for `LinearSpectrum`, bypassing the deadband when rotation, idle breathing, beat pulse, `Aura`/`Aurora`, or active `peak_alphas` fade is active.
4. **Single-Pass GLES 3.1 Shaders & CPU Fallbacks (`radial_gpu.rs`, `radial_render.rs`, `linear_gpu.rs`, `linear_render.rs`):**
   - Radial: single-pass `800×480` FBO shader + `400×240` 1D-Polar-Profile LUT CPU fallback (`~5 µs/frame` contour + `256`-entry `exp_glow_lut` + `64`-entry Oklab LUT).
   - Linear: single-pass `752×424` FBO shader (`376×212` half-res FBO for `Aurora`) exporting straight-alpha RGB for Slint 1.19 `AlphaType::Unpremul` + `376×212` column-major `SharedPixelBuffer` CPU fallback.
5. **Per-Visualizer Customization in "Music Visualizer" Settings (`config.rs`, `settings_catalog.rs`, `settings_view.slint`):**
   - **Main "Music Visualizer" Settings Screen:**
     - Global rows: `Auto-Start Visualizer`, `Auto-Start Delay`, `Default Visualizer` (default: `Liquid Halo`), `Visualizer Frame Rate`, and shared DSP `Spectral Tilt` / `Silence Gate`.
     - M3 section divider followed by **one `ExpressiveListRow` entry per visualizer**, each opening its own dedicated `SettingSubScreen`:
       - **Liquid Halo** → dedicated sub-screen (`RadialVizConfig` for `LiquidHalo`)
       - **Nebula Ring** → dedicated sub-screen (`RadialVizConfig` for `NebulaRing`)
       - **Circular Bars** → dedicated sub-screen (`RadialVizConfig` for `CircularBars`, including `Bar Shape`: `Classic` vs `Organic Petals`)
       - **Silk Wave** → dedicated sub-screen (`LinearVizConfig` for `SilkWave`)
       - **Northern Aurora** → dedicated sub-screen (`LinearVizConfig` for `NorthernAurora`)
       - **Spectrum Bars** → dedicated sub-screen (`LinearVizConfig` for `SpectrumBars`)
       - **LED Matrix** → dedicated sub-screen (`LinearVizConfig` for `LedMatrix`, including `LED Pitch`)
     - Persisted cleanly in `CoreConfig` (`config.json`) with per-visualizer config structs defaulting to each visualizer's curated preset values (and partial JSON `preset` inheritance) and validated on load.

---

## 3. Implemented Components

1. **DSP, AGC, 60 Hz Interpolation & Gravity Peak Physics:** `dsp_math.rs`, `worker.rs`, `tests/visualizer_integration.rs`.
2. **OKLCH Palette Remapping, Oklab LUT & Deadband Tuning:** `palette.rs`, `visualizer_bridge.rs`.
3. **Multi-Style Single-Pass GLES 3.1 Shaders & CPU Fallbacks:** `radial_gpu.rs`, `radial_render.rs`, `linear_gpu.rs`, `linear_render.rs`.
4. **Multi-Mode Fork & Per-Visualizer Settings Sub-Screens:** `config.rs`, `settings_catalog.rs`, `settings_view.slint`, `shell.rs`, `visualizer_overlay.slint`, `appwindow.slint`.
