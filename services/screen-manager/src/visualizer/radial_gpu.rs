//! OpenGL ES 3.1 (`#version 310 es`) GPU shader renderer for the 48-spoke Radial FFT visualizer.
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

use super::dsp_math::ERB_BAND_COUNT;
use super::radial_render::RadialPalette;
use crate::ui::MainWindow;

/// Native pixel width and height of the GPU-rendered Radial FFT FBO texture (`456×456`).
pub const RADIAL_GPU_SIZE: u32 = 456;

const RADIAL_GPU_SIZE_I32: i32 = 456;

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
uniform vec3 u_base;
uniform vec3 u_mid;
uniform vec3 u_high;
uniform vec3 u_tip;

out vec4 frag_color;

const float CENTER = 228.0;
const float R_INNER = 122.0;
const float MAX_BAR_LEN = 102.0;
const float R_OUTER = R_INNER + MAX_BAR_LEN;
const float MIN_BAR_LEN = 3.0;
const float SPOKE_HALF_WIDTH = 4.25;
const float PI = 3.14159265358979323846;
const float TWO_PI = 6.28318530717958647692;
const float SPOKE_STEP = PI / 24.0;

int spoke_to_band(int k) {
    if (k < 12) {
        return 2 * k;
    } else if (k < 24) {
        return 2 * (23 - k) + 1;
    } else if (k < 36) {
        return 2 * (k - 24);
    } else {
        return 2 * (47 - k) + 1;
    }
}

vec3 sample_gradient(float t) {
    float tc = clamp(t, 0.0, 1.0);
    if (tc <= 0.25) {
        return mix(u_tip, u_high, tc / 0.25);
    } else if (tc <= 0.80) {
        return mix(u_high, u_mid, (tc - 0.25) / 0.55);
    } else {
        return mix(u_mid, u_base, (tc - 0.80) / 0.20);
    }
}

void main() {
    vec2 d = gl_FragCoord.xy - vec2(CENTER);
    float r2 = dot(d, d);
    if (r2 < (R_INNER - 2.0) * (R_INNER - 2.0) || r2 > (R_OUTER + 2.0) * (R_OUTER + 2.0)) {
        frag_color = vec4(0.0);
        return;
    }

    // Clockwise angle from 12 o'clock (dx=0, dy<0) in [0, 2*PI).
    float theta = atan(d.x, -d.y);
    if (theta < 0.0) {
        theta += TWO_PI;
    }

    int k = clamp(int(floor(theta / SPOKE_STEP)), 0, 47);
    float ang = (float(k) + 0.5) * SPOKE_STEP;
    vec2 u = vec2(sin(ang), -cos(ang));
    vec2 p = vec2(cos(ang), sin(ang));

    float radial = dot(d, u);
    float perp = abs(dot(d, p));
    if (radial < R_INNER || perp >= SPOKE_HALF_WIDTH) {
        frag_color = vec4(0.0);
        return;
    }

    int band = spoke_to_band(k);
    float bar_len = max(MAX_BAR_LEN * clamp(u_bars[band], 0.0, 1.0), MIN_BAR_LEN);
    float bar_end = R_INNER + bar_len;
    if (radial > bar_end) {
        frag_color = vec4(0.0);
        return;
    }

    float edge_alpha = clamp(SPOKE_HALF_WIDTH - perp, 0.0, 1.0);
    float tip_alpha = clamp(bar_end - radial + 0.5, 0.0, 1.0);
    float alpha = edge_alpha * tip_alpha;
    if (alpha <= 0.0) {
        frag_color = vec4(0.0);
        return;
    }

    float grad_t = clamp((R_OUTER - radial) / MAX_BAR_LEN, 0.0, 1.0);
    vec3 rgb = sample_gradient(grad_t);
    frag_color = vec4(rgb, alpha);
}
";

/// Maps a 0..47 spoke index (clockwise from 12 o'clock) to its 0..23 ERB band index.
///
/// Mirrors the 4-quadrant butterfly symmetry used by [`super::RadialFftRenderer`].
#[must_use]
pub const fn spoke_band_index(spoke: u32) -> usize {
    let k = spoke % 48;
    if k < 12 {
        (2 * k) as usize
    } else if k < 24 {
        (2 * (23 - k) + 1) as usize
    } else if k < 36 {
        (2 * (k - 24)) as usize
    } else {
        (2 * (47 - k) + 1) as usize
    }
}

/// Shared CPU↔GPU state for the ping-pong FBO Radial FFT renderer.
#[derive(Debug)]
pub struct RadialGpuShared {
    bars: [f32; ERB_BAND_COUNT],
    palette: RadialPalette,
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
        Self {
            bars: [0.0; ERB_BAND_COUNT],
            palette: RadialPalette::default(),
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

    /// Queues a new frame in the inactive ping-pong FBO slot and returns its borrowed [`slint::Image`].
    pub fn queue_frame(
        &mut self,
        bars: &[f32; ERB_BAND_COUNT],
        palette: RadialPalette,
    ) -> Option<slint::Image> {
        if self.failed {
            return None;
        }
        let images = self.slot_images.as_ref()?;
        self.target_slot = 1 - self.target_slot;
        self.bars = *bars;
        self.palette = palette;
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
            (self.target_slot, self.bars, self.palette)
        })
    }
}

struct GlRadialResources {
    gl: glow::Context,
    program: glow::Program,
    vao: glow::VertexArray,
    fbos: [glow::Framebuffer; 2],
    textures: [glow::Texture; 2],
    u_bars: Option<glow::UniformLocation>,
    u_base: Option<glow::UniformLocation>,
    u_mid: Option<glow::UniformLocation>,
    u_high: Option<glow::UniformLocation>,
    u_tip: Option<glow::UniformLocation>,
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
                let size = [RADIAL_GPU_SIZE, RADIAL_GPU_SIZE].into();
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

            let program = program.expect("program initialized");
            let vao = vao.expect("vao initialized");
            let fbos = [fbos[0], fbos[1]];
            let textures = [textures[0], textures[1]];
            let u_bars = gl.get_uniform_location(program, "u_bars");
            let u_base = gl.get_uniform_location(program, "u_base");
            let u_mid = gl.get_uniform_location(program, "u_mid");
            let u_high = gl.get_uniform_location(program, "u_high");
            let u_tip = gl.get_uniform_location(program, "u_tip");

            Ok((
                Self {
                    gl,
                    program,
                    vao,
                    fbos,
                    textures,
                    u_bars,
                    u_base,
                    u_mid,
                    u_high,
                    u_tip,
                },
                images,
            ))
        }
    }

    fn render_slot(&self, slot: usize, bars: &[f32; ERB_BAND_COUNT], palette: &RadialPalette) {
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
            gl.viewport(0, 0, RADIAL_GPU_SIZE_I32, RADIAL_GPU_SIZE_I32);
            gl.color_mask(true, true, true, true);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);

            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));
            if let Some(loc) = self.u_bars.as_ref() {
                gl.uniform_1_f32_slice(Some(loc), bars);
            }
            set_rgb_uniform(gl, self.u_base.as_ref(), palette.base);
            set_rgb_uniform(gl, self.u_mid.as_ref(), palette.mid);
            set_rgb_uniform(gl, self.u_high.as_ref(), palette.high);
            set_rgb_uniform(gl, self.u_tip.as_ref(), palette.tip);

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

fn handle_notifier_event(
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
                    let (bars, palette, slot) = {
                        let mut st = shared_ref.borrow_mut();
                        st.slot_images = Some(images);
                        st.dirty = false;
                        st.failed = false;
                        (st.bars, st.palette, st.target_slot)
                    };
                    resources.render_slot(slot, &bars, &palette);
                    *gpu_res = Some(resources);
                    tracing::info!(
                        size = RADIAL_GPU_SIZE,
                        "Radial FFT GLES 3.1 FBO renderer initialized"
                    );
                }
                Err(err) => {
                    shared_ref.borrow_mut().failed = true;
                    tracing::warn!(
                        error = %err,
                        "Radial FFT GPU shader init failed; using CPU fallback"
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
                    (st.target_slot, st.bars, st.palette)
                })
            };
            if let Some((slot, bars, palette)) = pending {
                resources.render_slot(slot, &bars, &palette);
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
///
/// On non-OpenGL backends (e.g. test software renderer), `set_rendering_notifier` returns
/// an error and `shared` remains uninitialized so CPU rendering stays active.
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
            "OpenGL rendering notifier unavailable; Radial FFT will use CPU fallback"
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
            RADIAL_GPU_SIZE_I32,
            RADIAL_GPU_SIZE_I32,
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
/// Caller must have an active OpenGL ES context and valid `program` bound.
unsafe fn set_rgb_uniform(gl: &glow::Context, loc: Option<&glow::UniformLocation>, rgb: [u8; 3]) {
    if let Some(l) = loc {
        // SAFETY: Caller guarantees active GL context and bound program.
        unsafe {
            gl.uniform_3_f32(
                Some(l),
                f32::from(rgb[0]) / 255.0,
                f32::from(rgb[1]) / 255.0,
                f32::from(rgb[2]) / 255.0,
            );
        }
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
