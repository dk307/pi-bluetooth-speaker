//! OpenGL ES 3.1 (`#version 310 es`) single-pass GPU shader renderer for all 4 radial
//! visualizer styles (`Wave`, `Aura`, `Petals`, `Bars`) on Raspberry Pi 4 `VideoCore` VI.
//!
//! Renders at native `456×456` directly into ping-pong `GL_RGBA8` FBO textures inside Slint's
//! [`slint::RenderingState::BeforeRendering`] callback and exposes the textures zero-copy via
//! [`slint::BorrowedOpenGLTextureBuilder`]. When OpenGL is unavailable (for example under the
//! offscreen software [`crate::ui::FramebufferPlatform`] used in tests), [`RadialGpuShared`] stays
//! uninitialized and [`crate::ui::VisualizerUiState`] falls back to [`super::RadialFftRenderer`].

use std::cell::RefCell;
use std::num::NonZeroU32;
use std::rc::Rc;

use glow::HasContext;
use slint::{
    BorrowedOpenGLTextureBuilder, BorrowedOpenGLTextureOrigin, ComponentHandle, GraphicsAPI,
    RenderingState,
};

use crate::config::SymmetryMode;
use crate::ui::MainWindow;

use super::dsp_math::ERB_BAND_COUNT;
use super::palette::{GPU_GRADIENT_STOPS, GradientLut, RadialPalette};
use super::radial_render::{RadialFrameParams, spoke_band_index_for};

/// Native pixel width of the GPU-rendered full-screen Radial FBO texture (`800×480`).
pub const RADIAL_GPU_WIDTH: u32 = 800;

/// Native pixel height of the GPU-rendered full-screen Radial FBO texture (`800×480`).
pub const RADIAL_GPU_HEIGHT: u32 = 480;

const RADIAL_GPU_WIDTH_I32: i32 = 800;
const RADIAL_GPU_HEIGHT_I32: i32 = 480;

const VERTEX_SHADER_SRC: &str = r"#version 310 es
void main() {
    // Full-screen triangle covering clip space [-1, 1] with zero vertex buffers.
    vec2 pos = vec2(
        float((gl_VertexID & 1) << 2) - 1.0,
        float((gl_VertexID & 2) << 1) - 1.0
    );
    gl_Position = vec4(pos, 0.0, 1.0);
}
";

const FRAGMENT_SHADER_SRC: &str = r"#version 310 es
precision highp float;

uniform float u_bars[24];
uniform float u_echo[24];
uniform float u_peaks[24];
uniform float u_peak_alphas[24];
uniform vec3 u_grad[16];
uniform float u_beat;
uniform float u_time;
uniform float u_rot;
uniform float u_idle_mix;
uniform float u_glow;
uniform int u_style;
uniform int u_symmetry;
uniform int u_show_peaks;

out vec4 frag_color;

const vec2 CENTER = vec2(400.0, 240.0);
const float R_INNER = 122.0;
const float MAX_BAR_LEN = 96.0;
const float R_OUTER = R_INNER + MAX_BAR_LEN;
const float MIN_BAR_LEN = 3.0;
const float PI = 3.14159265358979323846;
const float TWO_PI = 6.28318530717958647692;
const float SPOKE_STEP = PI / 24.0;

int wrap48(int k) {
    // GLSL ES 3.x leaves `%` undefined for negative operands, so shift into [0, 48) first.
    int r = k;
    if (r < 0) {
        r += 48;
    }
    return r % 48;
}

int spoke_to_band(int k) {
    int m = wrap48(k);
    if (u_symmetry == 0) {
        // Mirror2: full 24-band bilateral mirror (bass at 6 o'clock, treble at 12 o'clock).
        return (m < 24) ? (23 - m) : (m - 24);
    } else if (u_symmetry == 1) {
        // Radial360: continuous sweep around the ring.
        return m / 2;
    } else if (u_symmetry == 2) {
        // Lotus3: 3-fold mirrored lotus every 120 deg.
        int lm = m % 16;
        int local = (lm < 8) ? lm : (15 - lm);
        return (local * 23) / 7;
    } else {
        // Quad4: legacy 4-quadrant even/odd butterfly.
        if (m < 12) {
            return 2 * m;
        } else if (m < 24) {
            return 2 * (23 - m) + 1;
        } else if (m < 36) {
            return 2 * (m - 24);
        } else {
            return 2 * (47 - m) + 1;
        }
    }
}

vec3 sample_lut(float t) {
    float x = clamp(t, 0.0, 1.0) * 15.0;
    int i0 = clamp(int(floor(x)), 0, 14);
    float f = x - float(i0);
    return mix(u_grad[i0], u_grad[i0 + 1], f);
}

float sample_bars_48(int k) {
    return clamp(u_bars[spoke_to_band(k)], 0.0, 1.0);
}

float sample_echo_48(int k) {
    return clamp(u_echo[spoke_to_band(k)], 0.0, 1.0);
}

float catmull_rom_bars(float u) {
    float fu = floor(u);
    int i = int(fu);
    float t = u - fu;
    float p0 = sample_bars_48(i - 1);
    float p1 = sample_bars_48(i);
    float p2 = sample_bars_48(i + 1);
    float p3 = sample_bars_48(i + 2);
    float t2 = t * t;
    float t3 = t2 * t;
    return clamp(
        0.5 * ((2.0 * p1)
            + (-p0 + p2) * t
            + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
            + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3),
        0.0,
        1.0
    );
}

float catmull_rom_echo(float u) {
    float fu = floor(u);
    int i = int(fu);
    float t = u - fu;
    float p0 = sample_echo_48(i - 1);
    float p1 = sample_echo_48(i);
    float p2 = sample_echo_48(i + 1);
    float p3 = sample_echo_48(i + 2);
    float t2 = t * t;
    float t3 = t2 * t;
    return clamp(
        0.5 * ((2.0 * p1)
            + (-p0 + p2) * t
            + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
            + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3),
        0.0,
        1.0
    );
}

// Inigo Quilez polynomial smooth-minimum for organic meniscus hub fillets.
float smin(float a, float b, float k) {
    float h = clamp(0.5 + 0.5 * (b - a) / k, 0.0, 1.0);
    return mix(b, a, h) - k * h * (1.0 - h);
}

// Monotonic falling edge avoiding GLSL ES undefined smoothstep(edge0 >= edge1).
float fade_out(float lo, float hi, float x) {
    return 1.0 - smoothstep(lo, hi, x);
}

// 2D capsule SDF along spoke axis from R_INNER to bar_end with semicircle cap radius cap_r.
float sd_spoke_capsule(vec2 d, int k, float cap_r, float idle_px, out float out_bar_len, out float out_peak_r) {
    int km = wrap48(k);
    float ang = (float(km) + 0.5) * SPOKE_STEP;
    vec2 u = vec2(sin(ang), -cos(ang));
    vec2 p = vec2(cos(ang), sin(ang));
    int band = spoke_to_band(km);
    float bar_len = max(MAX_BAR_LEN * clamp(u_bars[band], 0.0, 1.0), MIN_BAR_LEN) + idle_px;
    out_bar_len = bar_len;
    out_peak_r = R_INNER + max(MAX_BAR_LEN * clamp(u_peaks[band], 0.0, 1.0), MIN_BAR_LEN) + idle_px;

    float radial = dot(d, u);
    float perp = abs(dot(d, p));
    float seg_end = max(R_INNER + cap_r, R_INNER + bar_len - cap_r);
    float clamped_r = clamp(radial, R_INNER, seg_end);
    return length(vec2(radial - clamped_r, perp)) - cap_r;
}

void main() {
    vec2 p_raw = gl_FragCoord.xy - CENTER;
    float r2 = dot(p_raw, p_raw);
    if (r2 < (R_INNER - 4.0) * (R_INNER - 4.0)) {
        frag_color = vec4(0.0);
        return;
    }

    // Apply ring rotation around the hub center.
    float cr = cos(u_rot);
    float sr = sin(u_rot);
    vec2 d = vec2(cr * p_raw.x + sr * p_raw.y, -sr * p_raw.x + cr * p_raw.y);
    float r = sqrt(r2);

    // Clockwise angle from 12 o'clock in [0, 2*PI).
    float theta = atan(d.x, -d.y);
    if (theta < 0.0) {
        theta += TWO_PI;
    }

    float glow_gain = clamp(u_glow, 0.0, 1.0) * (0.65 + 0.35 * u_beat);
    float breath_mod = 0.5 + 0.5 * sin(TWO_PI * 0.25 * u_time);
    float idle_px = u_idle_mix
        * (2.5 + 1.8 * sin(3.0 * theta + 0.6 * u_time) + 1.2 * sin(5.0 * theta - 0.4 * u_time))
        * (0.65 + 0.35 * breath_mod);

    // Angular color sweep around the ring (+-25% shift) + beat accent push toward tip.
    float ang_wash = 0.25 * (0.5 - 0.5 * cos(theta * 2.0 + u_time * 0.25)) + 0.12 * u_beat;

    vec3 core_col = vec3(0.0);
    vec3 glow_col = vec3(0.0);
    float core_alpha = 0.0;
    float glow_alpha = 0.0;

    if (u_style == 0) {
        // Style 0: Wave — Liquid Halo (dual-layer periodic Catmull-Rom ribbon + silk crest + bloom)
        float u = (theta / TWO_PI) * 48.0;
        float vf = catmull_rom_bars(u);
        float ve = catmull_rom_echo(u + 0.5);

        float r_front = R_INNER + max(MAX_BAR_LEN * vf, MIN_BAR_LEN) + idle_px;
        float r_echo = R_INNER + max(MAX_BAR_LEN * ve, MIN_BAR_LEN) + idle_px;
        float bar_len = max(r_front - R_INNER, MIN_BAR_LEN);

        float rel_t = clamp((r - R_INNER) / bar_len, 0.0, 1.0);
        float abs_t = clamp((r - R_INNER) / MAX_BAR_LEN, 0.0, 1.0);
        float grad_t = clamp(mix(abs_t, rel_t, 0.60) + ang_wash, 0.0, 1.0);

        float d_front = r - r_front;
        float d_echo = r - r_echo;
        float inner_mask = smoothstep(R_INNER - 1.0, R_INNER + 0.6, r);

        float front_edge = fade_out(-0.6, 0.6, d_front) * inner_mask;
        float silk_crest = fade_out(0.0, 2.5, abs(d_front)) * inner_mask;
        float front_a = front_edge * clamp(0.26 + 0.52 * rel_t + 0.48 * silk_crest, 0.0, 1.0);

        float echo_edge = fade_out(-0.8, 0.8, d_echo) * inner_mask;
        float echo_a = echo_edge * 0.36;

        core_alpha = max(front_a, echo_a);
        core_col = sample_lut(grad_t);
        // Highlight silk crest toward the vibrant tip stop.
        core_col = mix(core_col, sample_lut(1.0), silk_crest * 0.65);

        float outer_bloom = exp(-max(d_front, 0.0) / 18.0) * glow_gain * 0.78 * inner_mask;
        float echo_bloom = exp(-max(d_echo, 0.0) / 24.0) * glow_gain * 0.44 * inner_mask;
        float hub_aura = fade_out(0.0, 5.0 + 4.5 * u_beat, abs(r - R_INNER)) * (0.30 + 0.45 * u_beat);
        glow_alpha = clamp(max(outer_bloom, echo_bloom) + hub_aura, 0.0, 1.0);
        glow_col = sample_lut(clamp(grad_t + 0.15, 0.0, 1.0));
    } else if (u_style == 1) {
        // Style 1: Aura — Nebula Ring (soft radial corona bleeding across the full 800x480 screen)
        float u = (theta / TWO_PI) * 48.0;
        float ripple = 0.04 * sin(3.0 * theta + 0.8 * u_time);
        float vf = clamp(catmull_rom_bars(u) + ripple, 0.0, 1.0);
        float ve = clamp(catmull_rom_echo(u + 0.5) - ripple * 0.5, 0.0, 1.0);

        float reach = 18.0 + 135.0 * max(vf, ve * 0.85) + 18.0 * u_beat + idle_px * 1.5;
        float dr = max(r - R_INNER, 0.0);
        float density = exp(-pow(dr / max(reach, 1.0), 1.75));
        float inner_ring = fade_out(0.0, 4.5, abs(r - R_INNER)) * (0.45 + 0.35 * u_beat);
        float grad_t = clamp((dr / (MAX_BAR_LEN * 1.35)) * 0.85 + vf * 0.25 + ang_wash, 0.0, 1.0);

        core_alpha = inner_ring * 0.65;
        core_col = sample_lut(clamp(grad_t + 0.2, 0.0, 1.0));
        glow_alpha = clamp(density * (0.55 + 0.45 * glow_gain) + inner_ring * 0.5, 0.0, 1.0);
        glow_col = sample_lut(grad_t);
    } else if (u_style == 2) {
        // Style 2: Petals — 2D Capsule SDF + smin hub meniscus fillets + floating peak embers
        int k0 = clamp(int(floor(theta / SPOKE_STEP)), 0, 47);
        float best_d = 1e6;
        float best_len = MIN_BAR_LEN;
        float best_peak_d = 1e6;
        float best_peak_alpha = 0.0;

        for (int dk = -1; dk <= 1; dk++) {
            int k = k0 + dk;
            float bl = 0.0;
            float pr = 0.0;
            float d_cap = sd_spoke_capsule(d, k, 3.8, idle_px, bl, pr);
            if (d_cap < best_d) {
                best_d = d_cap;
                best_len = bl;
            }
            if (u_show_peaks != 0 && pr > R_INNER + MIN_BAR_LEN + 4.0) {
                int km = wrap48(k);
                float pa = clamp(u_peak_alphas[spoke_to_band(km)], 0.0, 1.0);
                if (pa > 0.01) {
                    float ang = (float(km) + 0.5) * SPOKE_STEP;
                    vec2 pk_pos = vec2(sin(ang), -cos(ang)) * (pr + 4.0);
                    float d_pk = length(d - pk_pos) - 2.2;
                    if (d_pk < best_peak_d) {
                        best_peak_d = d_pk;
                        best_peak_alpha = pa;
                    }
                }
            }
        }

        // Smooth meniscus blend into the hub base ring (k = 6.0 px).
        float d_ring = r - (R_INNER + 2.0);
        float d_org = smin(d_ring, best_d, 6.0);
        float inner_mask = smoothstep(R_INNER - 1.0, R_INNER + 0.5, r);

        float rel_t = clamp((r - R_INNER) / max(best_len, MIN_BAR_LEN), 0.0, 1.0);
        float abs_t = clamp((r - R_INNER) / MAX_BAR_LEN, 0.0, 1.0);
        float grad_t = clamp(mix(abs_t, rel_t, 0.60) + ang_wash * 0.7, 0.0, 1.0);

        float petal_a = fade_out(-0.6, 0.6, d_org) * inner_mask;
        float ember_a = (u_show_peaks != 0) ? fade_out(-0.6, 0.6, best_peak_d) * best_peak_alpha : 0.0;
        core_alpha = max(petal_a, ember_a);
        core_col = mix(sample_lut(grad_t), mix(sample_lut(1.0), vec3(1.0), 0.45), ember_a);

        float petal_glow = exp(-max(d_org, 0.0) / 8.0) * glow_gain * 0.70 * inner_mask;
        float ember_glow = (u_show_peaks != 0)
            ? exp(-max(best_peak_d, 0.0) / 5.0) * (0.45 + 0.40 * glow_gain) * best_peak_alpha
            : 0.0;
        glow_alpha = clamp(max(petal_glow, ember_glow), 0.0, 1.0);
        glow_col = mix(sample_lut(clamp(grad_t + 0.1, 0.0, 1.0)), sample_lut(1.0), ember_glow);
    } else {
        // Style 3: Bars — Modernized 48-spoke rounded-cap bars + floating peak caps + subtle glow
        int k0 = clamp(int(floor(theta / SPOKE_STEP)), 0, 47);
        float bl = 0.0;
        float pr = 0.0;
        float d_cap = sd_spoke_capsule(d, k0, 3.5, idle_px, bl, pr);
        float inner_mask = smoothstep(R_INNER - 0.8, R_INNER + 0.5, r);

        float rel_t = clamp((r - R_INNER) / max(bl, MIN_BAR_LEN), 0.0, 1.0);
        float abs_t = clamp((r - R_INNER) / MAX_BAR_LEN, 0.0, 1.0);
        float grad_t = clamp(mix(abs_t, rel_t, 0.60), 0.0, 1.0);

        float bar_a = fade_out(-0.6, 0.6, d_cap) * inner_mask;

        float peak_a = 0.0;
        float pa = clamp(u_peak_alphas[spoke_to_band(k0)], 0.0, 1.0);
        if (u_show_peaks != 0 && pa > 0.01 && pr > R_INNER + MIN_BAR_LEN + 3.0) {
            float ang = (float(k0) + 0.5) * SPOKE_STEP;
            vec2 u_vec = vec2(sin(ang), -cos(ang));
            vec2 p_vec = vec2(cos(ang), sin(ang));
            float radial = dot(d, u_vec);
            float perp = abs(dot(d, p_vec));
            float d_pk_r = abs(radial - (pr + 2.5)) - 1.5;
            float d_pk_p = perp - 3.5;
            float d_pk = max(d_pk_r, d_pk_p);
            peak_a = fade_out(-0.6, 0.6, d_pk) * pa;
        }

        core_alpha = max(bar_a, peak_a);
        core_col = mix(sample_lut(grad_t), mix(sample_lut(1.0), vec3(1.0), 0.35), peak_a);
        glow_alpha = exp(-max(d_cap, 0.0) / 5.0) * glow_gain * 0.50 * inner_mask;
        glow_col = sample_lut(clamp(grad_t + 0.1, 0.0, 1.0));
    }

    // Straight-alpha safe compositing (avoids dark fringes regardless of Slint renderer backend).
    float out_a = clamp(max(core_alpha, glow_alpha), 0.0, 1.0);
    if (out_a <= 0.002) {
        frag_color = vec4(0.0);
        return;
    }
    vec3 out_rgb = mix(glow_col, core_col, core_alpha);
    frag_color = vec4(out_rgb, out_a);
}
";

/// Maps a 0..47 spoke index (clockwise from 12 o'clock) to its 0..23 ERB band index
/// under legacy 4-quadrant butterfly symmetry.
#[must_use]
pub const fn spoke_band_index(spoke: u32) -> usize {
    spoke_band_index_for(spoke, SymmetryMode::Quad4)
}

/// Shared CPU↔GPU state for the ping-pong FBO Radial visualizer renderer.
#[derive(Debug)]
pub struct RadialGpuShared {
    frame: RadialFrameParams,
    cached_palette: RadialPalette,
    cached_vibrancy: f32,
    grad_lut: GradientLut,
    target_slot: usize,
    slot_images: Option<[slint::Image; 2]>,
    dirty: bool,
    failed: bool,
}

impl Default for RadialGpuShared {
    fn default() -> Self {
        Self::new()
    }
}

impl RadialGpuShared {
    /// Creates an uninitialized GPU state (ready to bind when OpenGL setup runs).
    #[must_use]
    pub fn new() -> Self {
        let palette = RadialPalette::default();
        let vibrancy = 1.05;
        Self {
            frame: RadialFrameParams::default(),
            cached_palette: palette,
            cached_vibrancy: vibrancy,
            grad_lut: GradientLut::from_palette(palette, vibrancy),
            target_slot: 0,
            slot_images: None,
            dirty: false,
            failed: false,
        }
    }

    /// Returns `true` when the OpenGL FBO textures are initialized and active.
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        self.slot_images.is_some() && !self.failed
    }

    /// Convenience wrapper queuing simple bars + palette (used by legacy tests).
    pub fn queue_frame(
        &mut self,
        bars: &[f32; ERB_BAND_COUNT],
        palette: RadialPalette,
    ) -> Option<slint::Image> {
        let params = RadialFrameParams::from_bars(*bars, palette);
        self.queue_frame_params(&params)
    }

    /// Queues a full [`RadialFrameParams`] frame in the inactive ping-pong FBO slot and returns
    /// its borrowed [`slint::Image`].
    pub fn queue_frame_params(&mut self, params: &RadialFrameParams) -> Option<slint::Image> {
        if self.failed {
            return None;
        }
        let v = params.vibrancy.clamp(0.0, 1.5);
        if self.cached_palette != params.palette || (self.cached_vibrancy - v).abs() > 1e-3 {
            self.cached_palette = params.palette;
            self.cached_vibrancy = v;
            self.grad_lut = GradientLut::from_palette(params.palette, v);
        }
        self.frame = params.clone();
        let images = self.slot_images.as_ref()?;
        self.target_slot = 1 - self.target_slot;
        self.dirty = true;
        Some(images[self.target_slot].clone())
    }

    /// Seeds synthetic ping-pong images for host tests without an OpenGL context.
    #[cfg(feature = "test-util")]
    pub fn set_test_slot_images(&mut self, images: [slint::Image; 2]) {
        self.slot_images = Some(images);
        self.failed = false;
    }

    /// Reads and clears the pending dirty frame state (test helper).
    #[cfg(feature = "test-util")]
    pub fn take_dirty_for_test(&mut self) -> Option<(usize, [f32; ERB_BAND_COUNT], RadialPalette)> {
        self.dirty.then(|| {
            self.dirty = false;
            (self.target_slot, self.frame.bars, self.frame.palette)
        })
    }
}

struct GlRadialUniforms {
    bars: Option<glow::UniformLocation>,
    echo: Option<glow::UniformLocation>,
    peaks: Option<glow::UniformLocation>,
    peak_alphas: Option<glow::UniformLocation>,
    grad: Option<glow::UniformLocation>,
    beat: Option<glow::UniformLocation>,
    time: Option<glow::UniformLocation>,
    rot: Option<glow::UniformLocation>,
    idle_mix: Option<glow::UniformLocation>,
    glow: Option<glow::UniformLocation>,
    style: Option<glow::UniformLocation>,
    symmetry: Option<glow::UniformLocation>,
    show_peaks: Option<glow::UniformLocation>,
}

impl GlRadialUniforms {
    unsafe fn query(gl: &glow::Context, program: glow::Program) -> Self {
        // SAFETY: Caller guarantees active GL context and linked program.
        unsafe {
            Self {
                bars: gl.get_uniform_location(program, "u_bars"),
                echo: gl.get_uniform_location(program, "u_echo"),
                peaks: gl.get_uniform_location(program, "u_peaks"),
                peak_alphas: gl.get_uniform_location(program, "u_peak_alphas"),
                grad: gl.get_uniform_location(program, "u_grad"),
                beat: gl.get_uniform_location(program, "u_beat"),
                time: gl.get_uniform_location(program, "u_time"),
                rot: gl.get_uniform_location(program, "u_rot"),
                idle_mix: gl.get_uniform_location(program, "u_idle_mix"),
                glow: gl.get_uniform_location(program, "u_glow"),
                style: gl.get_uniform_location(program, "u_style"),
                symmetry: gl.get_uniform_location(program, "u_symmetry"),
                show_peaks: gl.get_uniform_location(program, "u_show_peaks"),
            }
        }
    }
}

pub(crate) struct GlRadialResources {
    gl: glow::Context,
    program: glow::Program,
    vao: glow::VertexArray,
    fbos: [glow::Framebuffer; 2],
    textures: [glow::Texture; 2],
    uniforms: GlRadialUniforms,
}

impl GlRadialResources {
    fn init(gl: glow::Context) -> Result<(Self, [slint::Image; 2]), String> {
        // SAFETY: Called inside Slint's RenderingSetup with a current OpenGL ES context.
        unsafe {
            let prev_tex = gl.get_parameter_i32(glow::TEXTURE_BINDING_2D);
            let prev_fbo = gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING);
            let prev_unpack = gl.get_parameter_i32(glow::PIXEL_UNPACK_BUFFER_BINDING);
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);

            let mut program = None;
            let mut vao = None;
            let mut textures = Vec::with_capacity(2);
            let mut fbos = Vec::with_capacity(2);

            let res = (|| -> Result<([slint::Image; 2],), String> {
                program = Some(compile_program(
                    &gl,
                    VERTEX_SHADER_SRC,
                    FRAGMENT_SHADER_SRC,
                )?);
                vao = Some(
                    gl.create_vertex_array()
                        .map_err(|e| format!("create_vertex_array failed: {e}"))?,
                );
                let size = [RADIAL_GPU_WIDTH, RADIAL_GPU_HEIGHT].into();
                for _ in 0..2 {
                    let tex = create_rgba8_texture(&gl)?;
                    textures.push(tex);
                    fbos.push(create_fbo_for_texture(&gl, tex)?);
                }
                let images = [
                    BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(textures[0].0, size)
                        .origin(BorrowedOpenGLTextureOrigin::TopLeft)
                        .build(),
                    BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(textures[1].0, size)
                        .origin(BorrowedOpenGLTextureOrigin::TopLeft)
                        .build(),
                ];
                Ok((images,))
            })();

            gl.bind_buffer(
                glow::PIXEL_UNPACK_BUFFER,
                NonZeroU32::new(prev_unpack.cast_unsigned()).map(glow::NativeBuffer),
            );
            gl.bind_texture(
                glow::TEXTURE_2D,
                NonZeroU32::new(prev_tex.cast_unsigned()).map(glow::NativeTexture),
            );
            gl.bind_framebuffer(
                glow::FRAMEBUFFER,
                NonZeroU32::new(prev_fbo.cast_unsigned()).map(glow::NativeFramebuffer),
            );

            let (images,) = match res {
                Ok(v) => v,
                Err(err) => {
                    for f in fbos {
                        gl.delete_framebuffer(f);
                    }
                    for t in textures {
                        gl.delete_texture(t);
                    }
                    if let Some(v) = vao {
                        gl.delete_vertex_array(v);
                    }
                    if let Some(p) = program {
                        gl.delete_program(p);
                    }
                    return Err(err);
                }
            };

            let program = program.ok_or_else(|| "shader program not initialized".to_string())?;
            let vao = vao.ok_or_else(|| "vertex array object not initialized".to_string())?;
            let fbos = [fbos[0], fbos[1]];
            let textures = [textures[0], textures[1]];
            let uniforms = GlRadialUniforms::query(&gl, program);

            Ok((
                Self {
                    gl,
                    program,
                    vao,
                    fbos,
                    textures,
                    uniforms,
                },
                images,
            ))
        }
    }

    fn render_slot(
        &self,
        slot: usize,
        frame: &RadialFrameParams,
        grad_rgb: &[[f32; 3]; GPU_GRADIENT_STOPS],
    ) {
        // SAFETY: Called inside Slint's BeforeRendering with a current OpenGL ES context;
        // all mutated GL state is captured before drawing and restored before returning.
        unsafe {
            let gl = &self.gl;
            let prev_fbo = gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING);
            let prev_program = gl.get_parameter_i32(glow::CURRENT_PROGRAM);
            let prev_vao = gl.get_parameter_i32(glow::VERTEX_ARRAY_BINDING);
            let mut prev_viewport = [0i32; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut prev_viewport);
            let mut prev_mask = [0i32; 4];
            gl.get_parameter_i32_slice(glow::COLOR_WRITEMASK, &mut prev_mask);
            let was_blend = gl.is_enabled(glow::BLEND);
            let was_scissor = gl.is_enabled(glow::SCISSOR_TEST);
            let was_depth = gl.is_enabled(glow::DEPTH_TEST);
            let was_cull = gl.is_enabled(glow::CULL_FACE);

            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbos[slot]));
            gl.viewport(0, 0, RADIAL_GPU_WIDTH_I32, RADIAL_GPU_HEIGHT_I32);
            gl.color_mask(true, true, true, true);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);

            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));
            let u = &self.uniforms;
            if let Some(loc) = u.bars.as_ref() {
                gl.uniform_1_f32_slice(Some(loc), &frame.bars);
            }
            if let Some(loc) = u.echo.as_ref() {
                gl.uniform_1_f32_slice(Some(loc), &frame.echo_bars);
            }
            if let Some(loc) = u.peaks.as_ref() {
                gl.uniform_1_f32_slice(Some(loc), &frame.peaks);
            }
            if let Some(loc) = u.peak_alphas.as_ref() {
                gl.uniform_1_f32_slice(Some(loc), &frame.peak_alphas);
            }
            if let Some(loc) = u.grad.as_ref() {
                let mut flat = [0.0_f32; GPU_GRADIENT_STOPS * 3];
                for (i, rgb) in grad_rgb.iter().enumerate() {
                    flat[i * 3] = rgb[0];
                    flat[i * 3 + 1] = rgb[1];
                    flat[i * 3 + 2] = rgb[2];
                }
                gl.uniform_3_f32_slice(Some(loc), &flat);
            }
            if let Some(loc) = u.beat.as_ref() {
                gl.uniform_1_f32(Some(loc), frame.beat_pulse);
            }
            if let Some(loc) = u.time.as_ref() {
                gl.uniform_1_f32(Some(loc), frame.elapsed_secs);
            }
            if let Some(loc) = u.rot.as_ref() {
                gl.uniform_1_f32(Some(loc), frame.rotation_rad);
            }
            if let Some(loc) = u.idle_mix.as_ref() {
                gl.uniform_1_f32(Some(loc), frame.idle_mix);
            }
            if let Some(loc) = u.glow.as_ref() {
                gl.uniform_1_f32(Some(loc), frame.glow);
            }
            if let Some(loc) = u.style.as_ref() {
                gl.uniform_1_i32(Some(loc), frame.style.as_index());
            }
            if let Some(loc) = u.symmetry.as_ref() {
                gl.uniform_1_i32(Some(loc), frame.symmetry.as_index());
            }
            if let Some(loc) = u.show_peaks.as_ref() {
                gl.uniform_1_i32(Some(loc), i32::from(frame.show_peaks));
            }

            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            gl.bind_vertex_array(
                NonZeroU32::new(prev_vao.cast_unsigned()).map(glow::NativeVertexArray),
            );
            gl.use_program(NonZeroU32::new(prev_program.cast_unsigned()).map(glow::NativeProgram));
            gl.bind_framebuffer(
                glow::FRAMEBUFFER,
                NonZeroU32::new(prev_fbo.cast_unsigned()).map(glow::NativeFramebuffer),
            );
            gl.viewport(
                prev_viewport[0],
                prev_viewport[1],
                prev_viewport[2],
                prev_viewport[3],
            );
            gl.color_mask(
                prev_mask[0] != 0,
                prev_mask[1] != 0,
                prev_mask[2] != 0,
                prev_mask[3] != 0,
            );
            restore_cap(gl, glow::BLEND, was_blend);
            restore_cap(gl, glow::SCISSOR_TEST, was_scissor);
            restore_cap(gl, glow::DEPTH_TEST, was_depth);
            restore_cap(gl, glow::CULL_FACE, was_cull);
        }
    }

    fn teardown(self) {
        // SAFETY: Called inside Slint's RenderingTeardown with the owning OpenGL context current.
        unsafe {
            for fbo in self.fbos {
                self.gl.delete_framebuffer(fbo);
            }
            for tex in self.textures {
                self.gl.delete_texture(tex);
            }
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_program(self.program);
        }
    }
}

pub(crate) fn handle_notifier_event(
    state: &RenderingState,
    graphics_api: &GraphicsAPI<'_>,
    shared_ref: &Rc<RefCell<RadialGpuShared>>,
    gpu_res: &mut Option<GlRadialResources>,
) {
    match state {
        RenderingState::RenderingSetup => {
            let GraphicsAPI::NativeOpenGL { get_proc_address } = graphics_api else {
                return;
            };
            // SAFETY: `get_proc_address` is provided by Slint's active OpenGL context.
            let gl = unsafe { glow::Context::from_loader_function_cstr(get_proc_address) };
            match GlRadialResources::init(gl) {
                Ok((resources, images)) => {
                    let (frame, grad_rgb, slot) = {
                        let mut st = shared_ref.borrow_mut();
                        st.slot_images = Some(images);
                        st.dirty = false;
                        st.failed = false;
                        (st.frame.clone(), st.grad_lut.gpu_rgb, st.target_slot)
                    };
                    resources.render_slot(slot, &frame, &grad_rgb);
                    *gpu_res = Some(resources);
                    tracing::info!(
                        width = RADIAL_GPU_WIDTH,
                        height = RADIAL_GPU_HEIGHT,
                        "Radial multi-style GLES 3.1 FBO renderer initialized"
                    );
                }
                Err(err) => {
                    shared_ref.borrow_mut().failed = true;
                    tracing::warn!(
                        error = %err,
                        "Radial GPU shader init failed; using 1D-polar CPU fallback"
                    );
                }
            }
        }
        RenderingState::BeforeRendering => {
            let Some(resources) = gpu_res.as_ref() else {
                return;
            };
            let pending = {
                let mut st = shared_ref.borrow_mut();
                st.dirty.then(|| {
                    st.dirty = false;
                    (st.target_slot, st.frame.clone(), st.grad_lut.gpu_rgb)
                })
            };
            if let Some((slot, frame, grad_rgb)) = pending {
                resources.render_slot(slot, &frame, &grad_rgb);
            }
        }
        RenderingState::RenderingTeardown => {
            if let Some(resources) = gpu_res.take() {
                resources.teardown();
            }
            let mut st = shared_ref.borrow_mut();
            st.slot_images = None;
            st.dirty = false;
        }
        _ => {}
    }
}

/// Exercises `RenderingSetup` → `BeforeRendering` → `RenderingTeardown` against a caller-provided
/// OpenGL context (test helper).
#[cfg(feature = "test-util")]
pub fn exercise_gpu_notifier_with_proc_addr(
    shared: &Rc<RefCell<RadialGpuShared>>,
    get_proc_address: &dyn Fn(&core::ffi::CStr) -> *const core::ffi::c_void,
) {
    let mut gpu_res = None;
    let api = GraphicsAPI::NativeOpenGL { get_proc_address };
    handle_notifier_event(&RenderingState::RenderingSetup, &api, shared, &mut gpu_res);
    let _ = shared
        .borrow_mut()
        .queue_frame(&[0.5; ERB_BAND_COUNT], RadialPalette::default());
    handle_notifier_event(&RenderingState::BeforeRendering, &api, shared, &mut gpu_res);
    handle_notifier_event(&RenderingState::BeforeRendering, &api, shared, &mut gpu_res);
    handle_notifier_event(
        &RenderingState::RenderingTeardown,
        &api,
        shared,
        &mut gpu_res,
    );
}

/// Attaches the GLES 3.1 rendering notifier to `window`.
pub fn attach_radial_gpu_notifier(window: &MainWindow, shared: &Rc<RefCell<RadialGpuShared>>) {
    let shared_ref = Rc::clone(shared);
    let mut gpu_res: Option<GlRadialResources> = None;

    let res = window
        .window()
        .set_rendering_notifier(move |state, graphics_api| {
            handle_notifier_event(&state, graphics_api, &shared_ref, &mut gpu_res);
        });

    if let Err(err) = res {
        tracing::debug!(
            error = ?err,
            "OpenGL rendering notifier unavailable; Radial visualizer will use CPU fallback"
        );
    }
}

/// # Safety
/// Caller must have an active OpenGL ES context current on this thread.
unsafe fn compile_program(
    gl: &glow::Context,
    vs_src: &str,
    fs_src: &str,
) -> Result<glow::Program, String> {
    // SAFETY: Caller guarantees an active GL context.
    unsafe {
        let vs = compile_shader(gl, glow::VERTEX_SHADER, vs_src)?;
        let fs = compile_shader(gl, glow::FRAGMENT_SHADER, fs_src).inspect_err(|_| {
            gl.delete_shader(vs);
        })?;

        let program = gl
            .create_program()
            .map_err(|e| format!("create_program failed: {e}"))?;
        gl.attach_shader(program, vs);
        gl.attach_shader(program, fs);
        gl.link_program(program);
        gl.detach_shader(program, vs);
        gl.detach_shader(program, fs);
        gl.delete_shader(vs);
        gl.delete_shader(fs);

        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            gl.delete_program(program);
            return Err(format!("program link failed: {log}"));
        }
        Ok(program)
    }
}

/// # Safety
/// Caller must have an active OpenGL ES context current on this thread.
unsafe fn compile_shader(
    gl: &glow::Context,
    shader_type: u32,
    src: &str,
) -> Result<glow::Shader, String> {
    // SAFETY: Caller guarantees an active GL context.
    unsafe {
        let shader = gl
            .create_shader(shader_type)
            .map_err(|e| format!("create_shader failed: {e}"))?;
        gl.shader_source(shader, src);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            return Err(format!("shader compile failed: {log}"));
        }
        Ok(shader)
    }
}

/// # Safety
/// Caller must have an active OpenGL ES context current on this thread.
unsafe fn create_rgba8_texture(gl: &glow::Context) -> Result<glow::Texture, String> {
    // SAFETY: Caller guarantees an active GL context.
    unsafe {
        let tex = gl
            .create_texture()
            .map_err(|e| format!("create_texture failed: {e}"))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR.cast_signed(),
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR.cast_signed(),
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE.cast_signed(),
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE.cast_signed(),
        );
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8.cast_signed(),
            RADIAL_GPU_WIDTH_I32,
            RADIAL_GPU_HEIGHT_I32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        Ok(tex)
    }
}

/// # Safety
/// Caller must have an active OpenGL ES context current on this thread.
unsafe fn create_fbo_for_texture(
    gl: &glow::Context,
    tex: glow::Texture,
) -> Result<glow::Framebuffer, String> {
    // SAFETY: Caller guarantees an active GL context and valid `tex`.
    unsafe {
        let fbo = gl
            .create_framebuffer()
            .map_err(|e| format!("create_framebuffer failed: {e}"))?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(tex),
            0,
        );
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        if status != glow::FRAMEBUFFER_COMPLETE {
            gl.delete_framebuffer(fbo);
            return Err(format!("incomplete framebuffer status: 0x{status:x}"));
        }
        Ok(fbo)
    }
}

/// # Safety
/// Caller must have an active OpenGL ES context current on this thread.
unsafe fn restore_cap(gl: &glow::Context, cap: u32, enabled: bool) {
    // SAFETY: Caller guarantees an active GL context.
    unsafe {
        if enabled {
            gl.enable(cap);
        } else {
            gl.disable(cap);
        }
    }
}
