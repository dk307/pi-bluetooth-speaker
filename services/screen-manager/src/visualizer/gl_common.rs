//! Shared OpenGL ES helper functions for offscreen visualizer renderers.

use glow::HasContext;

/// Compiles a GLSL shader, deleting it and returning the info log on failure.
///
/// # Safety
/// Caller must have an active OpenGL ES context current on this thread.
pub(crate) unsafe fn compile_shader(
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

/// Allocates a `w x h` `RGBA8` 2D texture with linear filtering and edge clamping.
///
/// # Safety
/// Caller must have an active OpenGL ES context current on this thread.
pub(crate) unsafe fn create_rgba8_texture(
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

/// Creates a framebuffer object and attaches `tex` as `COLOR_ATTACHMENT0`.
///
/// # Safety
/// Caller must have an active OpenGL ES context current on this thread.
pub(crate) unsafe fn create_fbo_for_texture(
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

/// Restores a boolean GL capability flag to its prior state.
///
/// # Safety
/// Caller must have an active OpenGL ES context current on this thread.
pub(crate) unsafe fn restore_cap(gl: &glow::Context, cap: u32, enabled: bool) {
    // SAFETY: Caller guarantees an active GL context.
    unsafe {
        if enabled {
            gl.enable(cap);
        } else {
            gl.disable(cap);
        }
    }
}
