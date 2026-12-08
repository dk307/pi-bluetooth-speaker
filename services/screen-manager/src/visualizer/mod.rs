//! Real-time audio visualizer subsystem (`CamillaDSP` spectrum streaming, ERB mapping, ballistics).

pub mod dsp_math;
pub mod radial_gpu;
pub mod radial_render;
pub mod worker;

pub use dsp_math::{ERB_BAND_COUNT, ErbBandMapper, SpectrumBallistics};
pub use radial_gpu::{
    RADIAL_GPU_SIZE, RadialGpuShared, attach_radial_gpu_notifier, spoke_band_index,
};
pub use radial_render::{RADIAL_BUF_SIZE, RadialFftRenderer, RadialPalette};
pub use worker::{VisualizerController, VisualizerMode, VisualizerOutput};
