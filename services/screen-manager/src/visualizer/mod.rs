//! Real-time audio visualizer subsystem (`CamillaDSP` spectrum streaming, ERB mapping, ballistics).

pub mod dsp_math;
pub(crate) mod gl_common;
pub(crate) mod linear_gpu;
pub(crate) mod linear_render;
pub mod palette;
pub mod radial_gpu;
pub mod radial_render;
pub mod worker;

pub use dsp_math::{
    AdaptiveWindowAgc, BallisticsParams, ERB_BAND_COUNT, ErbBandMapper, OrganicBallistics,
    OrganicStepOutput, SpatialSmoothingKind, apply_spatial_smoothing, apply_spatial_smoothing_kind,
};
#[cfg(feature = "test-util")]
#[doc(inline)]
pub use linear_gpu::exercise_gpu_notifier_with_proc_addr as exercise_linear_gpu_notifier_with_proc_addr;
#[doc(inline)]
pub use linear_gpu::{LINEAR_GPU_HEIGHT, LINEAR_GPU_WIDTH, LinearGpuShared};
#[doc(inline)]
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
