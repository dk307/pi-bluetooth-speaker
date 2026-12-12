//! Bridge between [`crate::visualizer`] spectrum telemetry and Slint's [`MainWindow`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::config::{
    LinearPeakStyle, LinearStyle, LinearVizConfig, RadialStyle, RadialVizConfig, VisualizerSettings,
};
use crate::ui::{MainWindow, MaterialPalette, SpectrumBandItem};
use crate::visualizer::dsp_math::ERB_BAND_COUNT;
use crate::visualizer::linear_gpu::GlLinearResources;
use crate::visualizer::radial_gpu::GlRadialResources;
use crate::visualizer::{
    LINEAR_BUF_HEIGHT, LINEAR_BUF_WIDTH, LINEAR_GPU_HEIGHT, LINEAR_GPU_WIDTH, LinearFrameParams,
    LinearGpuShared, LinearSpectrumRenderer, RADIAL_GPU_HEIGHT, RADIAL_GPU_WIDTH,
    RadialFftRenderer, RadialFrameParams, RadialGpuShared, RadialPalette, VisualizerMode,
    VisualizerOutput, linear_gpu, radial_gpu,
};

/// Minimum normalized bar/peak delta (~0.2 px radial) before pushing a radial update.
const RADIAL_DEADBAND: f32 = 0.002;

/// Minimum normalized bar/peak delta (~0.42 px linear) before pushing a `LinearSpectrum` update.
const LINEAR_DEADBAND: f32 = 0.001;

/// Holds the pre-allocated 24-band [`VecModel`] and GPU/CPU Radial & Linear visualizer renderers.
pub struct VisualizerUiState {
    spectrum_bands: Rc<VecModel<SpectrumBandItem>>,
    radial_renderer: RefCell<RadialFftRenderer>,
    radial_gpu: Rc<RefCell<RadialGpuShared>>,
    radial_gpu_bound: Cell<bool>,
    linear_renderer: RefCell<LinearSpectrumRenderer>,
    linear_gpu: Rc<RefCell<LinearGpuShared>>,
    linear_gpu_bound: Cell<bool>,
    last_linear_bars: Cell<[f32; ERB_BAND_COUNT]>,
    last_linear_echo: Cell<[f32; ERB_BAND_COUNT]>,
    last_linear_peaks: Cell<[f32; ERB_BAND_COUNT]>,
    last_linear_peak_alphas: Cell<[f32; ERB_BAND_COUNT]>,
    last_linear_had_motion: Cell<bool>,
    last_linear_palette: Cell<Option<RadialPalette>>,
    last_linear_cfg: Cell<Option<LinearVizConfig>>,
    linear_initialized: Cell<bool>,
    last_radial_bars: Cell<[f32; ERB_BAND_COUNT]>,
    last_radial_echo: Cell<[f32; ERB_BAND_COUNT]>,
    last_radial_peaks: Cell<[f32; ERB_BAND_COUNT]>,
    last_radial_had_motion: Cell<bool>,
    last_radial_palette: Cell<Option<RadialPalette>>,
    last_radial_style: Cell<Option<RadialStyle>>,
    last_radial_cfg: Cell<Option<RadialVizConfig>>,
    radial_initialized: Cell<bool>,
}

impl std::fmt::Debug for VisualizerUiState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VisualizerUiState")
            .field("band_count", &self.spectrum_bands.row_count())
            .field("radial_initialized", &self.radial_initialized.get())
            .finish_non_exhaustive()
    }
}

impl Default for VisualizerUiState {
    fn default() -> Self {
        Self::new()
    }
}

impl VisualizerUiState {
    /// Pre-allocates the 24-band spectrum `VecModel` and the Radial LUT/GPU state.
    #[must_use]
    pub fn new() -> Self {
        let spectrum_bands = Rc::new(VecModel::from(vec![
            SpectrumBandItem {
                value: 0.0,
                peak: 0.0,
            };
            ERB_BAND_COUNT
        ]));
        Self {
            spectrum_bands,
            radial_renderer: RefCell::new(RadialFftRenderer::new()),
            radial_gpu: Rc::new(RefCell::new(RadialGpuShared::new())),
            radial_gpu_bound: Cell::new(false),
            linear_renderer: RefCell::new(LinearSpectrumRenderer::new()),
            linear_gpu: Rc::new(RefCell::new(LinearGpuShared::new())),
            linear_gpu_bound: Cell::new(false),
            last_linear_bars: Cell::new([0.0; ERB_BAND_COUNT]),
            last_linear_echo: Cell::new([0.0; ERB_BAND_COUNT]),
            last_linear_peaks: Cell::new([0.0; ERB_BAND_COUNT]),
            last_linear_peak_alphas: Cell::new([0.0; ERB_BAND_COUNT]),
            last_linear_had_motion: Cell::new(false),
            last_linear_palette: Cell::new(None),
            last_linear_cfg: Cell::new(None),
            linear_initialized: Cell::new(false),
            last_radial_bars: Cell::new([0.0; ERB_BAND_COUNT]),
            last_radial_echo: Cell::new([0.0; ERB_BAND_COUNT]),
            last_radial_peaks: Cell::new([0.0; ERB_BAND_COUNT]),
            last_radial_had_motion: Cell::new(false),
            last_radial_palette: Cell::new(None),
            last_radial_style: Cell::new(None),
            last_radial_cfg: Cell::new(None),
            radial_initialized: Cell::new(false),
        }
    }

    /// Binds the pre-allocated spectrum model and initial Radial/Linear images to `window`.
    pub fn bind_to_window(&self, window: &MainWindow) {
        window.set_viz_spectrum_bands(ModelRc::from(Rc::clone(&self.spectrum_bands)));
        let radial_ref = Rc::clone(&self.radial_gpu);
        let linear_ref = Rc::clone(&self.linear_gpu);
        let mut gl_radial: Option<GlRadialResources> = None;
        let mut gl_linear: Option<GlLinearResources> = None;
        if let Err(err) = window
            .window()
            .set_rendering_notifier(move |state, graphics_api| {
                radial_gpu::handle_notifier_event(
                    &state,
                    graphics_api,
                    &radial_ref,
                    &mut gl_radial,
                );
                linear_gpu::handle_notifier_event(
                    &state,
                    graphics_api,
                    &linear_ref,
                    &mut gl_linear,
                );
            })
        {
            tracing::debug!(
                error = ?err,
                "OpenGL rendering notifier unavailable; visualizers will use CPU fallback"
            );
        }

        let zero = VisualizerOutput::default();
        let default_mode = VisualizerMode::default();
        let default_cfg = RadialVizConfig::default_for(default_mode);
        let params = build_frame_params(
            &zero,
            radial_palette(window),
            RadialStyle::Wave,
            default_cfg,
        );
        self.render_radial_to_window(window, &params, default_cfg);

        let default_linear = LinearVizConfig::default();
        let linear_params =
            build_linear_frame_params(window, radial_palette(window), &zero, default_linear);
        self.render_linear_to_window(window, &linear_params, default_linear);
    }

    /// Pushes a [`VisualizerOutput`] frame to the active mode's Slint target only.
    pub fn apply_for_mode(
        &self,
        window: &MainWindow,
        mode: VisualizerMode,
        settings: &VisualizerSettings,
        out: &VisualizerOutput,
    ) {
        if let Some(cfg) = settings.radial_config(mode)
            && let Some(style) = mode.radial_style_for(cfg.bar_shape)
        {
            let palette = radial_palette(window);
            let gpu_needs_first_bind =
                !self.radial_gpu_bound.get() && self.radial_gpu.borrow().is_ready();
            let continuous_motion = cfg.rotation_deg_per_sec != 0
                || out.idle_mix > 0.002
                || out.beat_pulse > 0.005
                || matches!(style, RadialStyle::Aura)
                || (cfg.show_peaks
                    && style.supports_peaks()
                    && out.peak_alphas.iter().any(|&a| a > 0.005));
            let needs_render = !self.radial_initialized.get()
                || gpu_needs_first_bind
                || continuous_motion
                || self.last_radial_had_motion.get()
                || self.last_radial_palette.get() != Some(palette)
                || self.last_radial_style.get() != Some(style)
                || self.last_radial_cfg.get() != Some(cfg)
                || bars_changed(&self.last_radial_bars.get(), &out.spectrum_bars)
                || bars_changed(&self.last_radial_echo.get(), &out.echo_bars)
                || (cfg.show_peaks
                    && style.supports_peaks()
                    && bars_changed(&self.last_radial_peaks.get(), &out.spectrum_peaks));
            if needs_render {
                let params = build_frame_params(out, palette, style, cfg);
                self.render_radial_to_window(window, &params, cfg);
            }
            self.last_radial_had_motion.set(continuous_motion);
        } else {
            let cfg = settings.spectrum_bars.sanitized();
            let palette = radial_palette(window);
            let gpu_state_changed =
                self.linear_gpu.borrow().is_ready() != self.linear_gpu_bound.get();
            let has_active_peak_fade = !matches!(cfg.peak_style, LinearPeakStyle::Off)
                && out.peak_alphas.iter().any(|&a| a > 0.005);
            let continuous_motion = out.idle_mix > 0.002
                || out.beat_pulse > 0.005
                || matches!(cfg.style, LinearStyle::Aurora)
                || has_active_peak_fade;
            let needs_render = !self.linear_initialized.get()
                || gpu_state_changed
                || continuous_motion
                || self.last_linear_had_motion.get()
                || self.last_linear_palette.get() != Some(palette)
                || self.last_linear_cfg.get() != Some(cfg)
                || bars_changed_with(
                    &self.last_linear_bars.get(),
                    &out.spectrum_bars,
                    LINEAR_DEADBAND,
                )
                || bars_changed_with(
                    &self.last_linear_echo.get(),
                    &out.echo_bars,
                    LINEAR_DEADBAND,
                )
                || (!matches!(cfg.peak_style, LinearPeakStyle::Off)
                    && (bars_changed_with(
                        &self.last_linear_peaks.get(),
                        &out.spectrum_peaks,
                        LINEAR_DEADBAND,
                    ) || bars_changed_with(
                        &self.last_linear_peak_alphas.get(),
                        &out.peak_alphas,
                        LINEAR_DEADBAND,
                    )));
            if needs_render {
                let params = build_linear_frame_params(window, palette, out, cfg);
                self.render_linear_to_window(window, &params, cfg);
            }
            self.last_linear_had_motion.set(continuous_motion);
        }
    }

    /// Pushes a [`VisualizerOutput`] frame to `spectrum_bands`, skipping sub-pixel changes
    /// against the last *rendered* values.
    pub fn apply_output(&self, out: &VisualizerOutput) {
        let mut prev_bars = self.last_linear_bars.get();
        let mut prev_peaks = self.last_linear_peaks.get();
        let mut any_changed = false;

        for i in 0..ERB_BAND_COUNT {
            let v = out.spectrum_bars[i];
            let p = out.spectrum_peaks[i];
            if value_changed(prev_bars[i], v, LINEAR_DEADBAND)
                || value_changed(prev_peaks[i], p, LINEAR_DEADBAND)
            {
                self.spectrum_bands
                    .set_row_data(i, SpectrumBandItem { value: v, peak: p });
                prev_bars[i] = v;
                prev_peaks[i] = p;
                any_changed = true;
            }
        }

        if any_changed {
            self.last_linear_bars.set(prev_bars);
            self.last_linear_peaks.set(prev_peaks);
        }
    }

    fn render_radial_to_window(
        &self,
        window: &MainWindow,
        params: &RadialFrameParams,
        cfg: RadialVizConfig,
    ) {
        let gpu_img = self.radial_gpu.borrow_mut().queue_frame_params(params);
        let img = if let Some(gpu_img) = gpu_img {
            debug_assert_eq!(gpu_img.size(), [RADIAL_GPU_WIDTH, RADIAL_GPU_HEIGHT].into());
            self.radial_gpu_bound.set(true);
            gpu_img
        } else {
            self.radial_gpu_bound.set(false);
            self.radial_renderer.borrow_mut().render_frame(params)
        };
        window.set_viz_radial_image(img);
        self.last_radial_bars.set(params.bars);
        self.last_radial_echo.set(params.echo_bars);
        self.last_radial_peaks.set(params.peaks);
        self.last_radial_palette.set(Some(params.palette));
        self.last_radial_style.set(Some(params.style));
        self.last_radial_cfg.set(Some(cfg));
        self.radial_initialized.set(true);
    }

    fn render_linear_to_window(
        &self,
        window: &MainWindow,
        params: &LinearFrameParams,
        cfg: LinearVizConfig,
    ) {
        let gpu_img = self.linear_gpu.borrow_mut().queue_frame_params(params);
        let img = if let Some(gpu_img) = gpu_img {
            let expected = if matches!(params.style, LinearStyle::Aurora) {
                [LINEAR_BUF_WIDTH, LINEAR_BUF_HEIGHT]
            } else {
                [LINEAR_GPU_WIDTH, LINEAR_GPU_HEIGHT]
            };
            debug_assert_eq!(gpu_img.size(), expected.into());
            self.linear_gpu_bound.set(true);
            gpu_img
        } else {
            self.linear_gpu_bound.set(false);
            self.linear_renderer.borrow_mut().render_frame(params)
        };
        window.set_viz_linear_image(img);
        self.last_linear_bars.set(params.bars);
        self.last_linear_echo.set(params.echo_bars);
        self.last_linear_peaks.set(params.peaks);
        self.last_linear_peak_alphas.set(params.peak_alphas);
        self.last_linear_palette.set(Some(params.palette));
        self.last_linear_cfg.set(Some(cfg));
        self.linear_initialized.set(true);
    }
}

fn build_linear_frame_params(
    window: &MainWindow,
    palette: RadialPalette,
    out: &VisualizerOutput,
    cfg: LinearVizConfig,
) -> LinearFrameParams {
    let p = window.global::<MaterialPalette>();
    LinearFrameParams {
        bars: out.spectrum_bars,
        echo_bars: out.echo_bars,
        peaks: out.spectrum_peaks,
        peak_alphas: out.peak_alphas,
        palette,
        background: color_rgb(p.get_background()),
        outline: color_rgb(p.get_outline_variant()),
        style: cfg.style,
        layout: cfg.layout,
        horizon: cfg.horizon,
        vibrancy: cfg.vibrancy(),
        glow: cfg.glow(),
        beat_pulse: (out.beat_pulse * cfg.beat_accent()).clamp(0.0, 1.0),
        idle_mix: out.idle_mix,
        reflex_ratio: cfg.reflex_ratio(),
        peak_style: cfg.peak_style,
        led_pitch: cfg.led_pitch,
        show_grid: cfg.show_grid,
        elapsed_secs: out.elapsed_secs,
    }
}

fn build_frame_params(
    out: &VisualizerOutput,
    palette: RadialPalette,
    style: RadialStyle,
    cfg: RadialVizConfig,
) -> RadialFrameParams {
    RadialFrameParams {
        bars: out.spectrum_bars,
        echo_bars: out.echo_bars,
        peaks: out.spectrum_peaks,
        peak_alphas: out.peak_alphas,
        palette,
        style,
        symmetry: cfg.symmetry,
        vibrancy: cfg.vibrancy(),
        glow: cfg.glow(),
        beat_pulse: (out.beat_pulse * cfg.beat_accent()).clamp(0.0, 1.0),
        idle_mix: out.idle_mix,
        show_peaks: cfg.show_peaks && style.supports_peaks(),
        elapsed_secs: out.elapsed_secs,
        rotation_rad: out.rotation_rad,
    }
}

fn color_rgb(c: slint::Color) -> [u8; 3] {
    [c.red(), c.green(), c.blue()]
}

fn radial_palette(window: &MainWindow) -> RadialPalette {
    let p = window.global::<MaterialPalette>();
    RadialPalette {
        base: color_rgb(p.get_primary_container()),
        mid: color_rgb(p.get_primary()),
        high: color_rgb(p.get_secondary()),
        tip: color_rgb(p.get_tertiary()),
    }
}

fn value_changed(prev: f32, next: f32, deadband: f32) -> bool {
    (next - prev).abs() >= deadband || (next == 0.0 && prev != 0.0)
}

fn bars_changed(prev_bars: &[f32; ERB_BAND_COUNT], next_bars: &[f32; ERB_BAND_COUNT]) -> bool {
    bars_changed_with(prev_bars, next_bars, RADIAL_DEADBAND)
}

fn bars_changed_with(
    prev_bars: &[f32; ERB_BAND_COUNT],
    next_bars: &[f32; ERB_BAND_COUNT],
    deadband: f32,
) -> bool {
    (0..ERB_BAND_COUNT).any(|i| value_changed(prev_bars[i], next_bars[i], deadband))
}
