//! Host system (CPU thermal, memory, uptime, load) and systemd service collectors.

use std::fs;

use speaker_common::systemd::{ServiceState, SystemdManagerProxyBlocking, check_systemd_unit};
use speaker_hardware::temp::SocThermal;

use crate::types::{HealthStatus, ServiceDiagStatus, SystemDiag};

/// Core appliance systemd units monitored by the System & Services diagnostics view.
pub const CORE_SERVICES: [&str; 9] = [
    "audio-manager.service",
    "screen-manager.service",
    "bt-manager.service",
    "camilladsp.service",
    "mpd.service",
    "upmpdcli.service",
    "bluetooth.service",
    "bluealsa.service",
    "NetworkManager.service",
];

/// Returns a human-readable display name for a systemd service unit.
#[must_use]
pub fn service_display_name(unit: &str) -> &str {
    match unit {
        "audio-manager.service" => "Audio Manager",
        "screen-manager.service" => "Screen Manager",
        "bt-manager.service" => "Bluetooth Manager",
        "camilladsp.service" => "Audio DSP",
        "mpd.service" => "Music Player",
        "upmpdcli.service" => "UPnP / DLNA",
        "bluetooth.service" => "Bluetooth",
        "bluealsa.service" => "Bluetooth Audio",
        "NetworkManager.service" => "Network",
        other => other,
    }
}

/// Returns a clean, non-technical status label for a [`ServiceState`].
#[must_use]
pub const fn friendly_service_state(state: ServiceState) -> &'static str {
    match state {
        ServiceState::Active => "Running",
        ServiceState::Inactive => "Stopped",
        ServiceState::Failed => "Failed",
        ServiceState::NotFound => "Not Installed",
    }
}

/// Parses `/proc/meminfo` text and returns `(used_mib, total_mib)`.
#[must_use]
pub fn parse_meminfo(contents: &str) -> Option<(u64, u64)> {
    let mut total_kib: Option<u64> = None;
    let mut avail_kib: Option<u64> = None;

    for line in contents.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kib = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kib = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok());
        }
        if total_kib.is_some() && avail_kib.is_some() {
            break;
        }
    }

    let total = total_kib?;
    let avail = avail_kib.unwrap_or(0).min(total);
    let used_mib = total.saturating_sub(avail) / 1024;
    let mem_total_mib = total / 1024;
    Some((used_mib, mem_total_mib))
}

/// Parses `/proc/uptime` text and returns whole uptime seconds.
#[must_use]
pub fn parse_uptime_secs(contents: &str) -> Option<u64> {
    let first = contents.split_whitespace().next()?;
    let secs = first.parse::<f64>().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "uptime is bounded by non-negative finite check and fits u64"
    )]
    Some(secs as u64)
}

/// Parses `/proc/loadavg` text and returns `"<1m> / <5m>"`.
#[must_use]
pub fn parse_loadavg(contents: &str) -> Option<Box<str>> {
    let mut parts = contents.split_whitespace();
    let one_s = parts.next()?;
    let five_s = parts.next()?;
    let one = one_s.parse::<f32>().ok()?;
    let five = five_s.parse::<f32>().ok()?;
    if !one.is_finite() || !five.is_finite() || one < 0.0 || five < 0.0 {
        return None;
    }
    Some(format!("{one_s} / {five_s}").into())
}

/// Formats uptime seconds into a concise human-readable duration (e.g. `"2d 4h 15m"`).
#[must_use]
pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m {}s", secs % 60)
    }
}

/// Computes overall [`HealthStatus`] from CPU temperature and systemd unit states.
#[must_use]
pub fn evaluate_system_health(
    cpu_temp_c: Option<f32>,
    services: &[ServiceDiagStatus],
) -> HealthStatus {
    if services.iter().any(|s| s.state == ServiceState::Failed)
        || cpu_temp_c.is_some_and(|t| t >= 82.0)
    {
        return HealthStatus::Error;
    }
    if cpu_temp_c.is_some_and(|t| t >= 72.0)
        || services
            .iter()
            .any(|s| matches!(s.state, ServiceState::Inactive | ServiceState::NotFound))
    {
        return HealthStatus::Warning;
    }
    HealthStatus::Healthy
}

/// Collects live host system metrics and systemd unit states (blocking I/O).
#[must_use]
pub fn collect_system_diagnostics() -> SystemDiag {
    let cpu_temp_c = SocThermal::read().ok().map(|t| t.temperature().celsius());
    let (mem_used_mib, mem_total_mib) = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| parse_meminfo(&s))
        .map_or((None, None), |(u, t)| (Some(u), Some(t)));
    let uptime_secs = fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| parse_uptime_secs(&s));
    let load_avg = fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| parse_loadavg(&s));

    let services = probe_core_services();
    let health = if services.is_empty() && cpu_temp_c.is_none() {
        HealthStatus::Unavailable
    } else if services.is_empty() {
        evaluate_system_health(cpu_temp_c, &[]).max(HealthStatus::Warning)
    } else {
        evaluate_system_health(cpu_temp_c, &services)
    };

    SystemDiag {
        health,
        cpu_temp_c,
        mem_used_mib,
        mem_total_mib,
        uptime_secs,
        load_avg,
        services,
    }
}

fn probe_core_services() -> Vec<ServiceDiagStatus> {
    let Ok(conn) = zbus::blocking::Connection::system() else {
        return Vec::new();
    };
    let Ok(manager) = SystemdManagerProxyBlocking::new(&conn) else {
        return Vec::new();
    };

    CORE_SERVICES
        .iter()
        .map(|&unit| {
            let state = check_systemd_unit(&conn, &manager, unit).unwrap_or(ServiceState::Failed);
            ServiceDiagStatus {
                unit: unit.into(),
                state,
            }
        })
        .collect()
}
