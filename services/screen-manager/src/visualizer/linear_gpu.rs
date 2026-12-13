//! OpenGL ES 3.1 (`#version 310 es`) single-pass GPU shader renderer for all 4 linear
//! visualizer styles (`SilkWave`, `Pillars`, `Aurora`, `LedMatrix`).
//!
//! Renders at native `752×424` (and half-resolution `376×212` for `Aurora`) directly into
//! ping-pong `GL_RGBA8` FBO textures inside Slint's [`slint::RenderingState::BeforeRendering`]
//! callback and exposes the textures zero-copy via [`slint::BorrowedOpenGLTextureBuilder`].
//! When OpenGL is unavailable, [`LinearGpuShared`] stays uninitialized and
//! [`crate::ui::VisualizerUiState`] falls back to [`super::LinearSpectrumRenderer`].

use std::cell::RefCell;
use std::num::NonZeroU32;
use std::rc::Rc;

use glow::HasContext;
use slint::{
    BorrowedOpenGLTextureBuilder, BorrowedOpenGLTextureOrigin, GraphicsAPI, RenderingState,
};

use crate::config::{HorizonMode, LinearLayout, LinearPeakStyle, LinearStyle};

use super::linear_render::{LINEAR_BUF_HEIGHT, LINEAR_BUF_WIDTH, LinearFrameParams};
use super::palette::{GPU_GRADIENT_STOPS, GradientLut, RadialPalette};

/// Native pixel width of the GPU-rendered Linear FBO texture (`752×424`).
pub const LINEAR_GPU_WIDTH: u32 = 752;

/// Native pixel height of the GPU-rendered Linear FBO texture (`752×424`).
pub const LINEAR_GPU_HEIGHT: u32 = 424;

const FULL_W_I32: i32 = 752;
const FULL_H_I32: i32 = 424;
const HALF_W_I32: i32 = 376;
const HALF_H_I32: i32 = 212;

const VERTEX_SHADER_SRC: &str = r"#version 310 es
void main() {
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
uniform vec3 u_ghost_rgb;
uniform vec3 u_grid_rgb;
uniform vec2 u_res;
uniform float u_beat;
uniform float u_time;
uniform float u_idle_mix;
uniform float u_glow;
uniform float u_reflex_ratio;
uniform int u_style;
uniform int u_layout;
uniform int u_horizon;
uniform int u_peak_style;
uniform float u_led_pitch_px;
uniform float u_led_lit_px;
uniform float u_led_n_seg;
uniform int u_show_grid;

out vec4 frag_color;

const float TWO_PI = 6.28318530717958647692;

vec3 sample_lut(float t) {
    float x = clamp(t, 0.0, 1.0) * 15.0;
    int i0 = clamp(int(floor(x)), 0, 14);
    float f = x - float(i0);
    return mix(u_grad[i0], u_grad[i0 + 1], f);
}

int slot_to_band(int slot) {
    if (u_layout == 1) {
        return clamp(slot, 0, 23);
    }
    if (slot < 24) {
        return 23 - slot;
    }
    return clamp(slot - 24, 0, 23);
}

float eval_catmull_rom(int kind, float s) {
    int max_slot = (u_layout == 0) ? 47 : 23;
    float sc = clamp(s, 0.0, float(max_slot));
    int i1 = clamp(int(floor(sc)), 0, max_slot);
    float f = sc - float(i1);
    int i0 = max(i1 - 1, 0);
    int i2 = min(i1 + 1, max_slot);
    int i3 = min(i1 + 2, max_slot);

    int b0 = slot_to_band(i0);
    int b1 = slot_to_band(i1);
    int b2 = slot_to_band(i2);
    int b3 = slot_to_band(i3);

    float p0 = 0.0; float p1 = 0.0; float p2 = 0.0; float p3 = 0.0;
    if (kind == 0) {
        p0 = u_bars[b0]; p1 = u_bars[b1]; p2 = u_bars[b2]; p3 = u_bars[b3];
    } else if (kind == 1) {
        p0 = u_echo[b0]; p1 = u_echo[b1]; p2 = u_echo[b2]; p3 = u_echo[b3];
    } else if (kind == 2) {
        p0 = u_peaks[b0]; p1 = u_peaks[b1]; p2 = u_peaks[b2]; p3 = u_peaks[b3];
    } else {
        p0 = u_peak_alphas[b0]; p1 = u_peak_alphas[b1]; p2 = u_peak_alphas[b2]; p3 = u_peak_alphas[b3];
    }

    float f2 = f * f;
    float f3 = f2 * f;
    float v = 0.5 * ((2.0 * p1)
        + (-p0 + p2) * f
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * f2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * f3);
    return clamp(v, 0.0, 1.0);
}

float hybrid_grad_t(float elev, float bar_h, float amp) {
    float v_world = (amp > 1.0) ? clamp(elev / amp, 0.0, 1.0) : 0.0;
    float v_rel = (bar_h > 1.0) ? clamp(elev / bar_h, 0.0, 1.0) : 0.0;
    return clamp(0.65 * v_world + 0.35 * v_rel, 0.0, 1.0);
}

float smin_poly(float a, float b, float k) {
    float h = clamp(0.5 + 0.5 * (b - a) / k, 0.0, 1.0);
    return mix(b, a, h) - k * h * (1.0 - h);
}

float sd_round_box(vec2 p, vec2 half_size, float r) {
    vec2 q = abs(p) - (half_size - vec2(r));
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

vec3 sample_tinted_lut(float t, float freq_t) {
    vec3 base = sample_lut(t);
    return mix(base, u_grad[15], 0.15 * clamp(freq_t, 0.0, 1.0));
}

void main() {
    // gl_FragCoord.y = 0 at bottom in OpenGL; convert to top-down pixel y.
    float px = gl_FragCoord.x;
    float py = u_res.y - gl_FragCoord.y;
    float u = px / u_res.x;
    float scale = u_res.y / 424.0;

    float baseline_y = u_res.y;
    float up_amp = u_res.y;
    float down_amp = 0.0;
    if (u_horizon == 0) {
        float ratio = clamp(u_reflex_ratio, 0.0, 0.45);
        up_amp = u_res.y * (1.0 - ratio);
        down_amp = u_res.y * ratio;
        baseline_y = up_amp;
    } else if (u_horizon == 1) {
        up_amp = u_res.y * 0.5;
        down_amp = u_res.y * 0.5;
        baseline_y = up_amp;
    }

    bool below = py > baseline_y;
    if (below && down_amp <= 0.5) {
        frag_color = vec4(0.0);
        return;
    }

    float elev = below ? (py - baseline_y) : (baseline_y - py);
    float amp = below ? down_amp : up_amp;
    float reflex_att = 1.0;
    if (below && u_horizon == 0) {
        reflex_att = 0.22 * pow(1.0 - clamp(elev / max(down_amp, 1.0), 0.0, 1.0), 1.4);
    }

    int slot_count = (u_layout == 0) ? 48 : 24;
    float freq_t = (u_layout == 0) ? abs(u - 0.5) * 2.0 : u;
    float s = u * float(slot_count - 1);
    float breath = 0.0;
    if (u_idle_mix > 0.002) {
        float wave = 0.5 + 0.5 * sin(u * TWO_PI * 1.5 - u_time * 1.57);
        breath = u_idle_mix * (0.04 + 0.08 * wave);
    }

    vec3 col = vec3(0.0);
    float alpha = 0.0;

    if (u_style == 0) {
        // SilkWave: dual-layer Catmull-Rom mountain + luminous ridge + horizon glow
        float front_v = clamp(eval_catmull_rom(0, s) + breath, 0.0, 1.0);
        float echo_v = clamp(eval_catmull_rom(1, s) + breath * 0.7, 0.0, 1.0);
        float h_front = max(front_v * amp, 1.5 * scale);
        float h_echo = max(echo_v * amp, 1.5 * scale);

        if (elev <= h_echo) {
            float ea = 0.28 * reflex_att;
            vec3 ec = sample_lut(hybrid_grad_t(elev, h_echo, amp));
            col += ec * ea;
            alpha = max(alpha, ea);
        } else if (u_glow > 0.01 && !below) {
            float ge = exp(-(elev - h_echo) / (16.0 * scale)) * 0.20 * u_glow;
            col += sample_lut(echo_v) * ge;
            alpha = max(alpha, ge);
        }

        if (elev <= h_front) {
            float fill = (0.35 + 0.45 * (elev / h_front)) * reflex_att;
            float ridge = (1.0 - smoothstep(0.0, 2.5 * scale, abs(elev - h_front))) * reflex_att;
            float fa = max(fill, ridge);
            vec3 fc = sample_tinted_lut(hybrid_grad_t(elev, h_front, amp), freq_t);
            col = col * (1.0 - fa) + fc * fa + vec3(0.18) * ridge;
            alpha = max(alpha, fa);
        } else if (u_glow > 0.01 && (!below || u_horizon == 1)) {
            float gl = exp(-(elev - h_front) / (12.0 * scale)) * (0.45 + 0.25 * u_beat) * u_glow;
            col += sample_lut(front_v) * gl;
            alpha = max(alpha, gl);
        }

        if (u_horizon == 0 || u_horizon == 1) {
            float hl = (1.0 - smoothstep(0.0, 1.8 * scale, abs(py - baseline_y))) * (0.45 + 0.30 * u_beat);
            col += sample_lut(0.25) * hl;
            alpha = max(alpha, hl);
        }

        if (!below && u_peak_style != 3) {
            float pv = eval_catmull_rom(2, s);
            float pa = eval_catmull_rom(3, s);
            if (pa > 0.01) {
                float h_peak = max(pv * amp, 1.5 * scale);
                float pl = (1.0 - smoothstep(0.0, 1.8 * scale, abs(elev - h_peak))) * pa;
                col = mix(col, sample_lut(pv), pl);
                alpha = max(alpha, pl);
            }
        }
    } else if (u_style == 1) {
        // Pillars: rounded 2D SDF capsules with smooth-min horizon fillet + distinct peak styles
        float slot_w = u_res.x / float(slot_count);
        float gap = (slot_count == 48) ? (3.5 * scale) : (6.0 * scale);
        float half_w = max((slot_w - gap) * 0.5, 2.0 * scale);
        float slot_f = floor(px / slot_w);
        int slot_i = clamp(int(slot_f), 0, slot_count - 1);
        int band = slot_to_band(slot_i);
        float dx = abs(px - (slot_f + 0.5) * slot_w);

        float front_v = clamp(u_bars[band] + breath, 0.0, 1.0);
        float bar_h = max(front_v * amp, 2.5 * scale);
        float r_cap = min(half_w, bar_h * 0.5);
        float seg_top = max(bar_h - r_cap, 0.0);
        float cy = clamp(elev, 0.0, seg_top);
        float d_cap = length(vec2(dx, elev - cy)) - r_cap;
        float d_base = abs(py - baseline_y) - 1.0 * scale;
        float dist = smin_poly(d_cap, d_base, 7.0 * scale);

        if (dist <= 0.8 * scale) {
            float cov = (1.0 - smoothstep(-0.6 * scale, 0.8 * scale, dist)) * reflex_att;
            vec3 pc = sample_tinted_lut(hybrid_grad_t(elev, bar_h, amp), freq_t);
            col = pc * cov;
            alpha = cov;
        } else if (u_glow > 0.01 && (!below || u_horizon == 1)) {
            float gl = exp(-dist / (9.0 * scale)) * 0.42 * u_glow;
            col = sample_lut(front_v) * gl;
            alpha = gl;
        }

        if (!below && u_peak_style == 2) {
            // PeakLine: continuous Catmull-Rom peak contour line
            float pv = eval_catmull_rom(2, s);
            float pa = eval_catmull_rom(3, s);
            if (pa > 0.01) {
                float h_peak = max(pv * amp, 2.0 * scale);
                float pl = (1.0 - smoothstep(0.0, 1.8 * scale, abs(elev - h_peak))) * pa;
                col = mix(col, sample_lut(pv), pl);
                alpha = max(alpha, pl);
            }
        } else if (!below && u_peak_style != 3) {
            float pa = u_peak_alphas[band];
            if (pa > 0.01) {
                float pv = u_peaks[band];
                float py_peak = max(pv * amp, 3.0 * scale);
                vec3 pc = sample_lut(pv);
                if (u_peak_style == 0) {
                    // GravityEmber: glowing floating pill ember with soft halo
                    float cap_d = length(vec2(max(dx - max(half_w - 1.5 * scale, 1.0), 0.0), elev - py_peak)) - 1.5 * scale;
                    float p_cov = (1.0 - smoothstep(-0.4 * scale, 1.0 * scale, cap_d)) * pa;
                    float p_glow = exp(-max(cap_d, 0.0) / (6.0 * scale)) * 0.45 * u_glow * pa;
                    col += pc * p_glow;
                    col = mix(col, pc + vec3(0.15), p_cov);
                    alpha = max(alpha, max(p_cov, p_glow));
                } else {
                    // FadeCap: crisp flat horizontal cap without halo
                    float cap_d = max(dx - half_w, abs(elev - py_peak) - 1.2 * scale);
                    float p_cov = (1.0 - smoothstep(-0.4 * scale, 0.8 * scale, cap_d)) * pa;
                    col = mix(col, pc, p_cov);
                    alpha = max(alpha, p_cov);
                }
            }
        }
    } else if (u_style == 2) {
        // Aurora: 3 drifting harmonic light curtains
        float front_v = clamp(eval_catmull_rom(0, s) + breath, 0.0, 1.0);
        float low_e = (u_bars[0] + u_bars[1] + u_bars[2] + u_bars[3] + u_bars[4] + u_bars[5]) / 6.0;
        float mid_e = (u_bars[6] + u_bars[7] + u_bars[8] + u_bars[9] + u_bars[10]
            + u_bars[11] + u_bars[12] + u_bars[13] + u_bars[14] + u_bars[15]) / 10.0;
        float high_e = (u_bars[16] + u_bars[17] + u_bars[18] + u_bars[19]
            + u_bars[20] + u_bars[21] + u_bars[22] + u_bars[23]) / 8.0;

        float c1 = 0.5 + 0.5 * sin(u * 7.0 + u_time * 0.35);
        float c2 = 0.5 + 0.5 * sin(u * 11.0 - u_time * 0.25 + 1.3);
        float c3 = 0.5 + 0.5 * sin(u * 17.0 + u_time * 0.45 + 2.7);

        float reach = max((0.18 + 0.65 * front_v + 0.15 * u_beat) * amp, 4.0 * scale);
        float y_norm = max(elev / reach, 0.0);
        float curtain = exp(-pow(y_norm, 1.8))
            * (0.45 + 0.25 * c1 * (0.4 + low_e) + 0.20 * c2 * (0.4 + mid_e) + 0.15 * c3 * (0.4 + high_e))
            * (0.65 + 0.35 * u_glow)
            * reflex_att;
        alpha = clamp(curtain, 0.0, 1.0);
        col = sample_tinted_lut(clamp(y_norm * 0.7 + 0.3 * c2, 0.0, 1.0), freq_t) * alpha;
    } else {
        // LedMatrix: symmetrically centered integer-aligned rounded LED bricks + ghost cells
        float slot_w = u_res.x / float(slot_count);
        float gap = (slot_count == 48) ? (3.5 * scale) : (6.0 * scale);
        float half_w = max((slot_w - gap) * 0.5, 2.0 * scale);
        float slot_f = floor(px / slot_w);
        int slot_i = clamp(int(slot_f), 0, slot_count - 1);
        int band = slot_to_band(slot_i);
        float dx = abs(px - (slot_f + 0.5) * slot_w);

        if (dx <= half_w + 1.0 * scale) {
            float pitch = u_led_pitch_px * scale;
            float lit_h = u_led_lit_px * scale;
            float cell_gap = max(pitch - lit_h, 0.0);
            float max_cells = max(floor((amp + cell_gap) / pitch), 1.0);
            float total_h = max_cells * pitch - cell_gap;
            float margin = max((amp - total_h) * 0.5, 0.0);
            float local_y = elev - margin;
            if (local_y >= 0.0 && local_y < total_h) {
                float cell_idx = floor(local_y / pitch);
                float in_cell = local_y - cell_idx * pitch;
                float r_brick = min(1.5 * scale, min(half_w, lit_h * 0.5));
                float d_brick = sd_round_box(vec2(dx, in_cell - lit_h * 0.5), vec2(half_w, lit_h * 0.5), r_brick);
                float cov = 1.0 - smoothstep(-0.5 * scale, 0.6 * scale, d_brick);
                if (cov > 0.01) {
                    float front_v = clamp(u_bars[band] + breath, 0.0, 1.0);
                    float lit_cells = floor(front_v * max_cells + 0.5);
                    float peak_cell = min(floor(u_peaks[band] * (u_led_n_seg * (amp / u_res.y))), max_cells - 1.0);
                    bool is_peak = !below && (u_peak_style != 3) && (u_peak_alphas[band] > 0.01) && (abs(cell_idx - peak_cell) < 0.5);

                    if (is_peak) {
                        float pa = u_peak_alphas[band] * cov;
                        col = sample_tinted_lut(u_peaks[band], freq_t) * pa;
                        alpha = pa;
                    } else if (cell_idx < lit_cells) {
                        float ct = hybrid_grad_t((cell_idx + 0.5) * pitch, lit_cells * pitch, amp);
                        float la = reflex_att * cov;
                        col = min(sample_tinted_lut(ct, freq_t) * (1.0 + 0.15 * u_glow), vec3(1.0)) * la;
                        alpha = la;
                    } else if (!below) {
                        alpha = 0.35 * cov;
                        col = u_ghost_rgb * alpha;
                    }
                }
            }
        }
    }

    if (u_show_grid != 0 && alpha < 0.25) {
        bool on_grid = abs(elev - up_amp * 0.25) < 0.7 * scale
            || abs(elev - up_amp * 0.50) < 0.7 * scale
            || abs(elev - up_amp * 0.75) < 0.7 * scale;
        if (on_grid && !below) {
            float ga = 0.25 * (1.0 - alpha);
            col += u_grid_rgb * ga;
            alpha = min(alpha + ga, 1.0);
        }
    }

    // Slint 1.19 Skia importer reads borrowed GL textures as AlphaType::Unpremul.
    float a_out = clamp(alpha, 0.0, 1.0);
    vec3 rgb_out = (a_out > 1e-4) ? (col / a_out) : vec3(0.0);
    frag_color = vec4(clamp(rgb_out, 0.0, 1.0), a_out);
}
";

/// Shared state between the UI frame updater and Slint's OpenGL `BeforeRendering` hook.
#[derive(Debug)]
pub struct LinearGpuShared {
    pending: LinearFrameParams,
    dirty: bool,
    full_slot_images: Option<[slint::Image; 2]>,
    half_slot_images: Option<[slint::Image; 2]>,
    front_idx: usize,
    use_half_res: bool,
}

impl Default for LinearGpuShared {
    fn default() -> Self {
        Self::new()
    }
}

impl LinearGpuShared {
    /// Creates an uninitialized GPU bridge (ready once `RenderingSetup` succeeds).
    #[must_use]
    pub fn new() -> Self {
        Self {
            pending: LinearFrameParams::default(),
            dirty: false,
            full_slot_images: None,
            half_slot_images: None,
            front_idx: 0,
            use_half_res: false,
        }
    }

    /// Returns `true` when the OpenGL FBO textures and shader compiled cleanly.
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        self.full_slot_images.is_some() && self.half_slot_images.is_some()
    }

    /// Queues `params` for the next GLES `BeforeRendering` pass and returns the active
    /// `BorrowedOpenGLTextureBuilder` [`slint::Image`], or `None` if GL is unavailable.
    pub fn queue_frame_params(&mut self, params: &LinearFrameParams) -> Option<slint::Image> {
        let half_res = matches!(params.style, LinearStyle::Aurora);
        let slots = if half_res {
            self.half_slot_images.as_ref()?
        } else {
            self.full_slot_images.as_ref()?
        };
        self.pending = params.clone();
        self.use_half_res = half_res;
        self.dirty = true;
        Some(slots[1 - self.front_idx].clone())
    }
}

struct GlSlotPair {
    fbos: [glow::Framebuffer; 2],
    textures: [glow::Texture; 2],
}

/// GLES 3.1 FBO + shader resources owned exclusively by the Slint render thread.
pub(crate) struct GlLinearResources {
    gl: glow::Context,
    program: glow::Program,
    vao: glow::VertexArray,
    full_slots: GlSlotPair,
    half_slots: GlSlotPair,
    loc_bars: Option<glow::UniformLocation>,
    loc_echo: Option<glow::UniformLocation>,
    loc_peaks: Option<glow::UniformLocation>,
    loc_peak_alphas: Option<glow::UniformLocation>,
    loc_grad: Option<glow::UniformLocation>,
    loc_ghost_rgb: Option<glow::UniformLocation>,
    loc_grid_rgb: Option<glow::UniformLocation>,
    loc_res: Option<glow::UniformLocation>,
    loc_beat: Option<glow::UniformLocation>,
    loc_time: Option<glow::UniformLocation>,
    loc_idle_mix: Option<glow::UniformLocation>,
    loc_glow: Option<glow::UniformLocation>,
    loc_reflex_ratio: Option<glow::UniformLocation>,
    loc_style: Option<glow::UniformLocation>,
    loc_layout: Option<glow::UniformLocation>,
    loc_horizon: Option<glow::UniformLocation>,
    loc_peak_style: Option<glow::UniformLocation>,
    loc_led_pitch_px: Option<glow::UniformLocation>,
    loc_led_lit_px: Option<glow::UniformLocation>,
    loc_led_n_seg: Option<glow::UniformLocation>,
    loc_show_grid: Option<glow::UniformLocation>,
    cached_palette: Option<(RadialPalette, u16)>,
    gpu_grad: [[f32; 3]; GPU_GRADIENT_STOPS],
}

impl GlLinearResources {
    /// # Safety
    /// Caller must have an active OpenGL ES context current on this thread.
    unsafe fn init(
        get_proc_address: &dyn Fn(&core::ffi::CStr) -> *const core::ffi::c_void,
    ) -> Result<Self, String> {
        // SAFETY: Caller guarantees an active GL context on this thread.
        unsafe {
            let gl = glow::Context::from_loader_function_cstr(get_proc_address);
            let program = compile_program(&gl, VERTEX_SHADER_SRC, FRAGMENT_SHADER_SRC)?;
            let vao = gl.create_vertex_array().map_err(|e| {
                gl.delete_program(program);
                format!("create_vertex_array failed: {e}")
            })?;
            let full_slots = create_slot_pair(&gl, FULL_W_I32, FULL_H_I32).inspect_err(|_| {
                gl.delete_vertex_array(vao);
                gl.delete_program(program);
            })?;
            let half_slots = create_slot_pair(&gl, HALF_W_I32, HALF_H_I32).inspect_err(|_| {
                for fbo in full_slots.fbos {
                    gl.delete_framebuffer(fbo);
                }
                for tex in full_slots.textures {
                    gl.delete_texture(tex);
                }
                gl.delete_vertex_array(vao);
                gl.delete_program(program);
            })?;

            let loc_bars = gl.get_uniform_location(program, "u_bars");
            let loc_echo = gl.get_uniform_location(program, "u_echo");
            let loc_peaks = gl.get_uniform_location(program, "u_peaks");
            let loc_peak_alphas = gl.get_uniform_location(program, "u_peak_alphas");
            let loc_grad = gl.get_uniform_location(program, "u_grad");
            let loc_ghost_rgb = gl.get_uniform_location(program, "u_ghost_rgb");
            let loc_grid_rgb = gl.get_uniform_location(program, "u_grid_rgb");
            let loc_res = gl.get_uniform_location(program, "u_res");
            let loc_beat = gl.get_uniform_location(program, "u_beat");
            let loc_time = gl.get_uniform_location(program, "u_time");
            let loc_idle_mix = gl.get_uniform_location(program, "u_idle_mix");
            let loc_glow = gl.get_uniform_location(program, "u_glow");
            let loc_reflex_ratio = gl.get_uniform_location(program, "u_reflex_ratio");
            let loc_style = gl.get_uniform_location(program, "u_style");
            let loc_layout = gl.get_uniform_location(program, "u_layout");
            let loc_horizon = gl.get_uniform_location(program, "u_horizon");
            let loc_peak_style = gl.get_uniform_location(program, "u_peak_style");
            let loc_led_pitch_px = gl.get_uniform_location(program, "u_led_pitch_px");
            let loc_led_lit_px = gl.get_uniform_location(program, "u_led_lit_px");
            let loc_led_n_seg = gl.get_uniform_location(program, "u_led_n_seg");
            let loc_show_grid = gl.get_uniform_location(program, "u_show_grid");

            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.bind_texture(glow::TEXTURE_2D, None);

            let default_palette = RadialPalette::default();
            let lut = GradientLut::from_palette(default_palette, 1.05);

            Ok(Self {
                gl,
                program,
                vao,
                full_slots,
                half_slots,
                loc_bars,
                loc_echo,
                loc_peaks,
                loc_peak_alphas,
                loc_grad,
                loc_ghost_rgb,
                loc_grid_rgb,
                loc_res,
                loc_beat,
                loc_time,
                loc_idle_mix,
                loc_glow,
                loc_reflex_ratio,
                loc_style,
                loc_layout,
                loc_horizon,
                loc_peak_style,
                loc_led_pitch_px,
                loc_led_lit_px,
                loc_led_n_seg,
                loc_show_grid,
                cached_palette: Some((default_palette, 105)),
                gpu_grad: lut.gpu_rgb,
            })
        }
    }

    fn slot_images(&self, half_res: bool) -> Result<[slint::Image; 2], String> {
        let (pair, w, h) = if half_res {
            (&self.half_slots, LINEAR_BUF_WIDTH, LINEAR_BUF_HEIGHT)
        } else {
            (&self.full_slots, LINEAR_GPU_WIDTH, LINEAR_GPU_HEIGHT)
        };
        let mut out = Vec::with_capacity(2);
        for tex in pair.textures {
            let id = NonZeroU32::new(tex.0.get()).ok_or("GL texture ID was zero")?;
            // SAFETY: `tex` is a valid RGBA8 GL_TEXTURE_2D owned by `self`.
            let img = unsafe {
                BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(id, [w, h].into())
                    .origin(BorrowedOpenGLTextureOrigin::BottomLeft)
                    .build()
            };
            out.push(img);
        }
        let [a, b]: [slint::Image; 2] = out.try_into().map_err(|_vec| "slot image count")?;
        Ok([a, b])
    }

    fn ensure_gradient_lut(&mut self, palette: RadialPalette, vibrancy: f32) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to 0..=150 before cast"
        )]
        let vib_key = (vibrancy.clamp(0.0, 1.5) * 100.0).round() as u16;
        if self.cached_palette != Some((palette, vib_key)) {
            self.gpu_grad = GradientLut::from_palette(palette, vibrancy).gpu_rgb;
            self.cached_palette = Some((palette, vib_key));
        }
    }

    /// # Safety
    /// Caller must have an active OpenGL ES context current on this thread.
    unsafe fn render_into_slot(
        &mut self,
        slot_idx: usize,
        half_res: bool,
        params: &LinearFrameParams,
    ) {
        self.ensure_gradient_lut(params.palette, params.vibrancy);
        let (fbo, vp_w, vp_h) = if half_res {
            (self.half_slots.fbos[slot_idx], HALF_W_I32, HALF_H_I32)
        } else {
            (self.full_slots.fbos[slot_idx], FULL_W_I32, FULL_H_I32)
        };

        let gl = &self.gl;
        // SAFETY: Caller guarantees an active GL context on this thread.
        unsafe {
            let prev_fbo = gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING);
            let prev_program = gl.get_parameter_i32(glow::CURRENT_PROGRAM);
            let prev_vao = gl.get_parameter_i32(glow::VERTEX_ARRAY_BINDING);
            let mut prev_viewport = [0_i32; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut prev_viewport);
            let mut prev_clear = [0.0_f32; 4];
            gl.get_parameter_f32_slice(glow::COLOR_CLEAR_VALUE, &mut prev_clear);
            let prev_blend = gl.is_enabled(glow::BLEND);
            let prev_depth = gl.is_enabled(glow::DEPTH_TEST);
            let prev_scissor = gl.is_enabled(glow::SCISSOR_TEST);
            let prev_cull = gl.is_enabled(glow::CULL_FACE);

            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.viewport(0, 0, vp_w, vp_h);
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::CULL_FACE);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);

            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));
            self.upload_uniforms(vp_w, vp_h, params);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            restore_cap(gl, glow::BLEND, prev_blend);
            restore_cap(gl, glow::DEPTH_TEST, prev_depth);
            restore_cap(gl, glow::SCISSOR_TEST, prev_scissor);
            restore_cap(gl, glow::CULL_FACE, prev_cull);
            gl.clear_color(prev_clear[0], prev_clear[1], prev_clear[2], prev_clear[3]);
            gl.viewport(
                prev_viewport[0],
                prev_viewport[1],
                prev_viewport[2],
                prev_viewport[3],
            );
            gl.bind_vertex_array(
                NonZeroU32::new(prev_vao.cast_unsigned()).map(glow::NativeVertexArray),
            );
            gl.use_program(NonZeroU32::new(prev_program.cast_unsigned()).map(glow::NativeProgram));
            gl.bind_framebuffer(
                glow::FRAMEBUFFER,
                NonZeroU32::new(prev_fbo.cast_unsigned()).map(glow::NativeFramebuffer),
            );
        }
    }

    /// # Safety
    /// Caller must have an active OpenGL ES context with `self.program` bound.
    unsafe fn upload_uniforms(&self, vp_w: i32, vp_h: i32, params: &LinearFrameParams) {
        let gl = &self.gl;
        // SAFETY: Caller guarantees `self.program` is bound on the active GL context.
        unsafe {
            if let Some(ref loc) = self.loc_bars {
                gl.uniform_1_f32_slice(Some(loc), &params.bars);
            }
            if let Some(ref loc) = self.loc_echo {
                gl.uniform_1_f32_slice(Some(loc), &params.echo_bars);
            }
            if let Some(ref loc) = self.loc_peaks {
                gl.uniform_1_f32_slice(Some(loc), &params.peaks);
            }
            if let Some(ref loc) = self.loc_peak_alphas {
                gl.uniform_1_f32_slice(Some(loc), &params.peak_alphas);
            }
            if let Some(ref loc) = self.loc_grad {
                let mut flat = [0.0_f32; GPU_GRADIENT_STOPS * 3];
                for (i, rgb) in self.gpu_grad.iter().enumerate() {
                    flat[i * 3] = rgb[0];
                    flat[i * 3 + 1] = rgb[1];
                    flat[i * 3 + 2] = rgb[2];
                }
                gl.uniform_3_f32_slice(Some(loc), &flat);
            }
            if let Some(ref loc) = self.loc_ghost_rgb {
                let g = blend_rgb_f32(params.background, params.outline, 0.14);
                gl.uniform_3_f32(Some(loc), g[0], g[1], g[2]);
            }
            if let Some(ref loc) = self.loc_grid_rgb {
                let g = blend_rgb_f32(params.background, params.outline, 0.22);
                gl.uniform_3_f32(Some(loc), g[0], g[1], g[2]);
            }
            if let Some(ref loc) = self.loc_res {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "vp_w/vp_h <= 752 is exact in f32"
                )]
                gl.uniform_2_f32(Some(loc), vp_w as f32, vp_h as f32);
            }
            if let Some(ref loc) = self.loc_beat {
                gl.uniform_1_f32(Some(loc), params.beat_pulse.clamp(0.0, 1.0));
            }
            if let Some(ref loc) = self.loc_time {
                gl.uniform_1_f32(Some(loc), params.elapsed_secs);
            }
            if let Some(ref loc) = self.loc_idle_mix {
                gl.uniform_1_f32(Some(loc), params.idle_mix.clamp(0.0, 1.0));
            }
            if let Some(ref loc) = self.loc_glow {
                gl.uniform_1_f32(Some(loc), params.glow.clamp(0.0, 1.0));
            }
            if let Some(ref loc) = self.loc_reflex_ratio {
                gl.uniform_1_f32(Some(loc), params.reflex_ratio.clamp(0.0, 0.45));
            }
            if let Some(ref loc) = self.loc_style {
                gl.uniform_1_i32(Some(loc), style_code(params.style));
            }
            if let Some(ref loc) = self.loc_layout {
                gl.uniform_1_i32(Some(loc), layout_code(params.layout));
            }
            if let Some(ref loc) = self.loc_horizon {
                gl.uniform_1_i32(Some(loc), horizon_code(params.horizon));
            }
            if let Some(ref loc) = self.loc_peak_style {
                gl.uniform_1_i32(Some(loc), peak_style_code(params.peak_style));
            }
            if let Some(ref loc) = self.loc_led_pitch_px {
                gl.uniform_1_f32(Some(loc), f32::from(params.led_pitch.px()));
            }
            if let Some(ref loc) = self.loc_led_lit_px {
                gl.uniform_1_f32(Some(loc), f32::from(params.led_pitch.lit_px()));
            }
            if let Some(ref loc) = self.loc_led_n_seg {
                gl.uniform_1_f32(Some(loc), f32::from(params.led_pitch.segment_count()));
            }
            if let Some(ref loc) = self.loc_show_grid {
                gl.uniform_1_i32(Some(loc), i32::from(params.show_grid));
            }
        }
    }

    fn teardown(self) {
        let gl = &self.gl;
        // SAFETY: `self` owns these GL objects and runs on the Slint render thread.
        unsafe {
            for fbo in self.full_slots.fbos.into_iter().chain(self.half_slots.fbos) {
                gl.delete_framebuffer(fbo);
            }
            for tex in self
                .full_slots
                .textures
                .into_iter()
                .chain(self.half_slots.textures)
            {
                gl.delete_texture(tex);
            }
            gl.delete_vertex_array(self.vao);
            gl.delete_program(self.program);
        }
    }
}

const fn style_code(style: LinearStyle) -> i32 {
    match style {
        LinearStyle::SilkWave => 0,
        LinearStyle::Pillars => 1,
        LinearStyle::Aurora => 2,
        LinearStyle::LedMatrix => 3,
    }
}

const fn layout_code(layout: LinearLayout) -> i32 {
    match layout {
        LinearLayout::CenterBass => 0,
        LinearLayout::ClassicLR => 1,
    }
}

const fn horizon_code(horizon: HorizonMode) -> i32 {
    match horizon {
        HorizonMode::Reflex => 0,
        HorizonMode::Symmetric => 1,
        HorizonMode::Grounded => 2,
    }
}

const fn peak_style_code(peak: LinearPeakStyle) -> i32 {
    match peak {
        LinearPeakStyle::GravityEmber => 0,
        LinearPeakStyle::FadeCap => 1,
        LinearPeakStyle::PeakLine => 2,
        LinearPeakStyle::Off => 3,
    }
}

#[inline]
fn blend_rgb_f32(a: [u8; 3], b: [u8; 3], t: f32) -> [f32; 3] {
    let tc = t.clamp(0.0, 1.0);
    [
        (f32::from(a[0]) + (f32::from(b[0]) - f32::from(a[0])) * tc) / 255.0,
        (f32::from(a[1]) + (f32::from(b[1]) - f32::from(a[1])) * tc) / 255.0,
        (f32::from(a[2]) + (f32::from(b[2]) - f32::from(a[2])) * tc) / 255.0,
    ]
}

pub(crate) fn handle_notifier_event(
    state: &RenderingState,
    graphics_api: &GraphicsAPI<'_>,
    shared_ref: &Rc<RefCell<LinearGpuShared>>,
    gpu_res: &mut Option<GlLinearResources>,
) {
    match state {
        RenderingState::RenderingSetup => {
            if let GraphicsAPI::NativeOpenGL { get_proc_address } = graphics_api {
                // SAFETY: Slint guarantees an active GL context during `RenderingSetup`.
                match unsafe { GlLinearResources::init(get_proc_address) } {
                    Ok(res) => match (res.slot_images(false), res.slot_images(true)) {
                        (Ok(full), Ok(half)) => {
                            let mut st = shared_ref.borrow_mut();
                            st.full_slot_images = Some(full);
                            st.half_slot_images = Some(half);
                            st.front_idx = 0;
                            *gpu_res = Some(res);
                        }
                        (Err(e), _) | (_, Err(e)) => {
                            tracing::warn!(error = %e, "Linear GPU slot image creation failed; using CPU fallback");
                            res.teardown();
                        }
                    },
                    Err(e) => {
                        tracing::warn!(error = %e, "Linear GLES 3.1 shader init failed; using CPU fallback");
                    }
                }
            }
        }
        RenderingState::BeforeRendering => {
            let Some(res) = gpu_res.as_mut() else {
                return;
            };
            let (dirty, next_slot, half_res, params) = {
                let mut st = shared_ref.borrow_mut();
                if !st.dirty {
                    return;
                }
                let next_slot = 1 - st.front_idx;
                st.front_idx = next_slot;
                st.dirty = false;
                (true, next_slot, st.use_half_res, st.pending.clone())
            };
            if dirty {
                // SAFETY: Slint guarantees an active GL context during `BeforeRendering`.
                unsafe {
                    res.render_into_slot(next_slot, half_res, &params);
                }
            }
        }
        RenderingState::RenderingTeardown => {
            if let Some(resources) = gpu_res.take() {
                resources.teardown();
            }
            let mut st = shared_ref.borrow_mut();
            st.full_slot_images = None;
            st.half_slot_images = None;
            st.dirty = false;
        }
        _ => {}
    }
}

/// Exercises `RenderingSetup` → `BeforeRendering` (full & half res) → `RenderingTeardown`
/// against a caller-provided OpenGL context (test helper).
///
/// # Safety
/// Caller must have an active OpenGL ES 3.1 context current on this thread and
/// `get_proc_address` must resolve valid GL entry points for that context.
#[cfg(feature = "test-util")]
pub unsafe fn exercise_gpu_notifier_with_proc_addr(
    shared: &Rc<RefCell<LinearGpuShared>>,
    get_proc_address: &dyn Fn(&core::ffi::CStr) -> *const core::ffi::c_void,
) {
    let mut gpu_res = None;
    let api = GraphicsAPI::NativeOpenGL { get_proc_address };
    handle_notifier_event(&RenderingState::RenderingSetup, &api, shared, &mut gpu_res);
    let _ = shared
        .borrow_mut()
        .queue_frame_params(&LinearFrameParams::default());
    handle_notifier_event(&RenderingState::BeforeRendering, &api, shared, &mut gpu_res);
    let aurora = LinearFrameParams {
        style: LinearStyle::Aurora,
        show_grid: true,
        ..LinearFrameParams::default()
    };
    let _ = shared.borrow_mut().queue_frame_params(&aurora);
    handle_notifier_event(&RenderingState::BeforeRendering, &api, shared, &mut gpu_res);
    let pillars = LinearFrameParams {
        style: LinearStyle::Pillars,
        layout: LinearLayout::ClassicLR,
        horizon: HorizonMode::Symmetric,
        peak_style: LinearPeakStyle::GravityEmber,
        peaks: [0.8; 24],
        peak_alphas: [0.9; 24],
        ..LinearFrameParams::default()
    };
    let _ = shared.borrow_mut().queue_frame_params(&pillars);
    handle_notifier_event(&RenderingState::BeforeRendering, &api, shared, &mut gpu_res);
    let led = LinearFrameParams {
        style: LinearStyle::LedMatrix,
        horizon: HorizonMode::Grounded,
        peak_style: LinearPeakStyle::PeakLine,
        ..pillars
    };
    let _ = shared.borrow_mut().queue_frame_params(&led);
    handle_notifier_event(&RenderingState::BeforeRendering, &api, shared, &mut gpu_res);
    let _ = shared.borrow().is_ready();
    handle_notifier_event(
        &RenderingState::RenderingTeardown,
        &api,
        shared,
        &mut gpu_res,
    );
}

/// # Safety
/// Caller must have an active OpenGL ES context current on this thread.
unsafe fn create_slot_pair(gl: &glow::Context, w: i32, h: i32) -> Result<GlSlotPair, String> {
    // SAFETY: Caller guarantees an active GL context.
    unsafe {
        let tex0 = create_rgba8_texture(gl, w, h)?;
        let tex1 = create_rgba8_texture(gl, w, h).inspect_err(|_| {
            gl.delete_texture(tex0);
        })?;
        let fbo0 = create_fbo_for_texture(gl, tex0).inspect_err(|_| {
            gl.delete_texture(tex0);
            gl.delete_texture(tex1);
        })?;
        let fbo1 = create_fbo_for_texture(gl, tex1).inspect_err(|_| {
            gl.delete_framebuffer(fbo0);
            gl.delete_texture(tex0);
            gl.delete_texture(tex1);
        })?;
        Ok(GlSlotPair {
            fbos: [fbo0, fbo1],
            textures: [tex0, tex1],
        })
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
        let program = gl.create_program().map_err(|e| {
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            format!("create_program failed: {e}")
        })?;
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
unsafe fn create_rgba8_texture(
    gl: &glow::Context,
    w: i32,
    h: i32,
) -> Result<glow::Texture, String> {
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
            w,
            h,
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
