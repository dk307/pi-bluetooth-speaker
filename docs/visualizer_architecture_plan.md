# Real-Time Audio Visualizer Architecture & Implementation Plan

**Status:** Implemented (`LiquidHalo`, `NebulaRing`, `PetalBloom`, `CircularBars`, `LinearSpectrum`)  
**Target Platform:** Raspberry Pi 4 Model B (BCM2711 / Cortex-A72 / VideoCore VI `V3D 4.2`, OpenGL ES 3.1, Slint `1.19.0` `renderer-skia-opengl` + `backend-linuxkms`)  
**Worktree:** `/root/pi-bluetooth-speaker-radial-viz` (`fix/radial-music-viz`)

---

## 1. Current Baseline (Implemented)

Full-screen (`800×480`) real-time audio visualizer in `speaker-dsp` and `screen-manager` driven by CamillaDSP 5.0 native `SubscribeSpectrum` WebSocket streaming:

- **Current Modes:**
  1. **Circular Bars (`RadialFft`)** — 48-bar 4-quadrant butterfly radial FFT around central circular album cover art (`r_inner = 122 px`, `max_bar_len = 102 px`, `r_outer = 224 px`), rendered at native `456×456` on Pi 4 via an OpenGL ES 3.1 ping-pong `GL_RGBA8` FBO shader (`services/screen-manager/src/visualizer/radial_gpu.rs` via `set_rendering_notifier` + `BorrowedOpenGLTextureBuilder`), with `228×228` CPU `SharedPixelBuffer` fallback (`radial_render.rs`) for offscreen tests.
  2. **Spectrum Bars (`LinearSpectrum`)** — 24-band Glasberg–Moore ERB vertical bars (`30 Hz – 18 kHz`) with `+3.0 dB/oct` tilt (1 kHz ref), `15 ms / 180 ms` ballistics, `3 px` peak-hold caps, and toggleable horizontal-slit LED mask PNG overlay (`spectrum-led-mask.png`). *(Left unchanged in this iteration; dedicated follow-up planned.)*
- **Navigation & Lifecycle:**
  - Launched from Now Playing cover-art button or **Auto-Start Visualizer** timer (`1..=60 s`, default `5 s`).
  - **Tap anywhere** to return to the previous tab; **Left / Right swipe** cycles between active visualizer modes.
  - **Event-driven resubscribe (`SubscribeState`):** Resubscribes automatically on `Running` / `Paused`, emits silent frames while stopped, and sends `StopSubscription` immediately on close (zero idle overhead).
  - **Pi 4 UI Optimizations:** Pauses `bg_column` and `NowPlayingView` animations while open; caches static cover-art hub and backdrop in GPU FBOs.

---

## 2. Phase 2 Redesign: Multi-Visualizer Fork & Organic Radial Engine

### 2.1 Root Causes Addressed
1. **Uneven ERB Bin Pooling & Fixed dBFS Window (`dsp_math.rs`):** `max()` across 20 sub-bass bins vs. 3 treble bins adds `+3.63 dB` artificial bass skew; fixed `-60..0 dBFS` flattens loud mixes and leaves quiet acoustic tracks barely moving.
2. **UI Deadband & Smoothness (`visualizer_bridge.rs`):** Keeps `0.003` deadband on `LinearSpectrum` while using `0.002` for radial modes and bypassing the deadband during continuous motion (`rotation`, `idle_mix`, `beat_pulse`, or `Aura`).
3. **Rigid Motion & Jitter (`dsp_math.rs`, `worker.rs`):** Uniform `15 ms / 180 ms` exponential decay and 40 Hz zero-order-hold (ZOH) steps produce mechanical motion.
4. **Desaturated M3 Dark-Theme Accents (`theme_engine.rs`):** Material 3 `SchemeTonalSpot` clamps dark-mode `secondary` to OKLCH chroma `~0.037` (near-gray), washing out the radial ring next to rich album art.
5. **Coarse 4-Quadrant Interleaving & Hard Spokes (`radial_gpu.rs`):** Even/odd butterfly skips 2 ERB bands per spoke with no curves, glow, or ambient motion.

### 2.2 New Visualizer Roster (`VisualizerMode`, Default = `Liquid Halo`)

All new radial visualizers share **one** single-pass GLES 3.1 FBO shader (`radial_gpu.rs`) and **one** `228×228` 1D-Polar-Profile LUT CPU fallback (`radial_render.rs`), parameterized per mode. **Spectrum Bars (`LinearSpectrum`) is intentionally left untouched (minimum change) for its own follow-up.**

| Mode | Variant | Config Slug | Display Name | Default Style & Character |
|---|---|---|---|---|
| `0` *(default)* | `LiquidHalo` | `"liquid_halo"` | `"Liquid Halo"` | Dual-layer periodic Catmull-Rom silk ribbon + slower translucent echo bloom, `Mirror2`, `3°/s` drift, Normal AGC, parabolic gravity, `idle_breath` |
| `1` | `NebulaRing` | `"nebula_ring"` | `"Nebula Ring"` | Soft radial corona density + harmonic ripple, `Lotus3`, `5°/s` drift, Lazy AGC, high smoothness & glow |
| `2` | `PetalBloom` | `"petal_bloom"` | `"Petal Bloom"` | 2D Capsule SDF (`r = 3.8 px`) + `smin(k = 6 px)` hub meniscus fillets + floating circular peak embers, `Mirror2`, anchored |
| `3` | `CircularBars` | `"circular_bars"` *(alias `"radial_fft"`)* | `"Circular Bars"` | Modernized 48-spoke rounded-cap bars (`r = 3.5 px`) + floating peak caps + subtle `5 px` glow, `Mirror2`, anchored |
| `4` | `LinearSpectrum` | `"linear_spectrum"` | `"Spectrum Bars"` | Existing 24-band ERB linear bars + LED mask *(minimal/no visual change in this PR; follow-up planned)* |

### 2.3 Five-Layer Pipeline Architecture (Radial Modes)
1. **Adaptive Signal Conditioning (`dsp_math.rs`):**
   - Hybrid `65% RMS + 35% Peak` (or L4 power-norm) per-band pooling; configurable spectral tilt (default `+4.25 dB/oct`, `0.0..=6.0`).
   - Squelch-gated dual-envelope `AdaptiveWindowAgc` (`AgcMode`: `Normal`, `Vivid`, `Lazy`, `Off`): `90th/20th` percentiles, `-66 dBFS` silence gate, fast ceiling attack (`0.12 s`) / slow release (`2.2 s`), floor tracker (`1.5 s`), `[26, 44] dB` clamped span, `0.82` `tanh` soft-knee, `γ = 1.15`.
2. **Decoupled 60 Hz Organic Physics (`worker.rs`, `dsp_math.rs`):**
   - Keep `CamillaDSP` at `40 Hz` (`25 ms`) by default while supporting `30 Hz` (`30 ms`) or `60 Hz` (`16 ms`) UI ticks via `Visualizer Frame Rate` with 1-frame linear target interpolation.
   - Frequency-dependent exponential attack (`14 ms` bass → `8 ms` treble) + parabolic gravity falloff (`g = 3.0 → 7.0/s²`, drag `1.2`), slower `echo_bars[24]` (`2.2×` slower decay), 5-tap Gaussian / Monstercat (`m = 1.5`) spatial smoothing, low-mid (`b = 0..5`) log-spectral-flux `beat_pulse`, and `0.25 Hz` `idle_mix` breathing.
3. **OKLCH Color Pipeline & Deadband Tuning (`palette.rs`, `visualizer_bridge.rs`):**
   - CPU-side hue-preserving OKLCH remapping (`L = 0.46 → 0.66 → 0.72 → 0.80`, monochrome guard `C > 0.015`, 16-step sRGB gamut binary search) + pre-baked 64-entry Oklab gradient LUT (`60%` bar-relative / `40%` world-space).
   - Diff `0.002` against `last_rendered_*` for radial modes (and `0.003` for `LinearSpectrum`), bypassing the radial deadband when rotation, idle breathing, beat pulse, or `Aura` is active.
4. **Single-Pass GLES 3.1 Shader & 1D-Polar-Profile CPU Fallback (`radial_gpu.rs`, `radial_render.rs`):**
   - Single-pass `456×456` FBO shader (`1.44–2.61 ms` est. on Pi 4 VideoCore VI, zero multi-pass blur TBDR stalls) with `1.0 px` analytic AA and analytical exponential glow (BlendAdd vs. straight-alpha verified on live Pi 4 under Skia-OpenGL).
   - `228×228` CPU fallback uses a 360-entry 1D polar contour LUT (`~5 µs/frame`) + static `256`-entry `exp_glow_lut` + `64`-entry Oklab `color_lut` (`~0.3–0.8 ms` on Pi 4 Cortex-A72).
5. **Per-Visualizer Customization in "Music Visualizer" Settings (`config.rs`, `settings_catalog.rs`, `settings_view.slint`):**
   - **Main "Music Visualizer" Settings Screen:**
     - Global rows: `Auto-Start Visualizer`, `Auto-Start Delay`, `Default Visualizer` (default: `Liquid Halo`), `Visualizer Frame Rate` (and optionally shared DSP `Spectral Tilt` / `Silence Gate`).
     - M3 section divider followed by **one `ExpressiveListRow` entry per visualizer**, each opening its own dedicated `SettingSubScreen`:
       - **Liquid Halo** → dedicated sub-screen (`RadialVizConfig` for `LiquidHalo`)
       - **Nebula Ring** → dedicated sub-screen (`RadialVizConfig` for `NebulaRing`)
       - **Petal Bloom** → dedicated sub-screen (`RadialVizConfig` for `PetalBloom`)
       - **Circular Bars** → dedicated sub-screen (`RadialVizConfig` for `CircularBars`)
       - **Spectrum Bars** → dedicated sub-screen (`24-Band LED Mask`; ready for the LED bars follow-up)
     - Persisted cleanly in `CoreConfig` (`config.toml`) with per-visualizer config structs defaulting to each visualizer's curated preset values and validated on load.

---

## 3. Implemented Components

1. **DSP, AGC, 60 Hz Interpolation & Physics:** `dsp_math.rs`, `worker.rs`, `tests/visualizer_integration.rs`.
2. **OKLCH Palette Remapping, Oklab LUT & Deadband Tuning:** `palette.rs`, `visualizer_bridge.rs`.
3. **Multi-Style Single-Pass GLES 3.1 Shader & 1D-Polar-Profile CPU Fallback:** `radial_gpu.rs`, `radial_render.rs`.
4. **Multi-Mode Fork & Per-Visualizer Settings Sub-Screens:** `config.rs`, `settings_catalog.rs`, `settings_view.slint`, `shell.rs`, `visualizer_overlay.slint`, `appwindow.slint`.
