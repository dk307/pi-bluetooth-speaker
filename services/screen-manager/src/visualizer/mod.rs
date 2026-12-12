//! Real-time audio visualizer subsystem (`CamillaDSP` spectrum streaming, ERB mapping, ballistics).

pub mod dsp_math;
pub mod linear_gpu;
pub mod linear_render;
pub mod palette;
pub mod radial_gpu;
pub mod radial_render;
pub mod worker;

pub use dsp_math::{
    AdaptiveWindowAgc, BallisticsParams, ERB_BAND_COUNT, ErbBandMapper, OrganicBallistics,
    OrganicStepOutput, SpatialSmoothingKind, SpectrumBallistics, apply_spatial_smoothing,
    apply_spatial_smoothing_kind,
};
pub use linear_gpu::{LINEAR_GPU_HEIGHT, LINEAR_GPU_WIDTH, LinearGpuShared};
pub use linear_render::{
    LINEAR_BUF_HEIGHT, LINEAR_BUF_WIDTH, LinearFrameParams, LinearSpectrumRenderer,
};
pub use palette::{
    GPU_GRADIENT_STOPS, GRADIENT_LUT_SIZE, GradientLut, RadialPalette, remap_palette_oklch,
};
pub use radial_gpu::{
    RADIAL_GPU_HEIGHT, RADIAL_GPU_WIDTH, RadialGpuShared, attach_radial_gpu_notifier,
    spoke_band_index,
};
pub use radial_render::{
    RADIAL_BUF_HEIGHT, RADIAL_BUF_WIDTH, RadialFftRenderer, RadialFrameParams, spoke_band_index_for,
};
pub use worker::{VisualizerController, VisualizerMode, VisualizerOutput};
