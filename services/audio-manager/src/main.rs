//! Audio Manager — single owner of Merus MA12070P amplifier volume/mute.
//!
//! This daemon is the exclusive hardware owner of the MA12070P amplifier.
//! All other components (bt-manager, screen-manager, future sources) are
//! clients that call the D-Bus API: `SetLevel(percent)`, `SetMute(bool)`.

use anyhow::Context;
use audio_manager::{Config, daemon::run_daemon};
use tracing::{error, info};

fn main() -> anyhow::Result<()> {
    // Initialize tracing first so the panic hook below can emit events.
    // `init_daemon_logging` defaults to `info` when `RUST_LOG` is unset;
    // a raw `EnvFilter::from_default_env()` yields an empty filter that
    // silences the daemon entirely under systemd (no `RUST_LOG` set).
    speaker_common::logging::init_daemon_logging();

    std::panic::set_hook(Box::new(|info| {
        error!(panic = %info, "Panic occurred");
    }));

    let config = Config::load()?;
    info!(?config, "Starting audio-manager");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("Failed to create tokio runtime")?;

    rt.block_on(run_daemon(config))
}
