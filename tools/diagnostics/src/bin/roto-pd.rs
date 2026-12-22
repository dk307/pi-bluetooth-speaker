//! Roto-PD ESP32-S3 power & telemetry controller diagnostic CLI utility.

use std::process::ExitCode;

speaker_common::glibc_compat!();

fn main() -> ExitCode {
    speaker_diagnostics::cli::roto_pd::main()
}
