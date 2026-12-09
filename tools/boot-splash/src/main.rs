//! Early boot framebuffer splash binary (`boot-splash`).

use std::path::Path;
use std::process::ExitCode;

use boot_splash::{
    DEFAULT_FB_NAME_PATH, DEFAULT_FB_PATH, DEFAULT_FB_WAIT, DEFAULT_HANDOFF_WAIT,
    open_and_draw_with_handoff,
};

fn main() -> ExitCode {
    if let Err(err) = open_and_draw_with_handoff(
        Path::new(DEFAULT_FB_PATH),
        Path::new(DEFAULT_FB_NAME_PATH),
        DEFAULT_FB_WAIT,
        DEFAULT_HANDOFF_WAIT,
    ) {
        eprintln!("boot-splash: failed to draw {DEFAULT_FB_PATH}: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
