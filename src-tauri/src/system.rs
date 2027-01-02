//! Read-only system status: CPU, RAM, disk (the one Jerry's folder lives
//! on), battery and uptime. Shown on demand — nothing is polled, nothing
//! is stored, nothing leaves the device. Built for the "disk almost
//! filled up" moment: one command answers "how much room is left?".

use std::path::Path;

use serde::Serialize;
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, RefreshKind, System};
use tauri::State;

use crate::AppState;

/// RAM in bytes. `available_bytes` is what the OS reports as usable right
/// now (free + reclaimable cache), not merely untouched pages.
#[derive(Serialize)]
pub struct RamStatus {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
}

/// The disk holding Jerry's data folder (models live there), not
/// necessarily the system disk.
#[derive(Serialize)]
pub struct DiskStatus {
    /// Mount point as the OS reports it, e.g. `/` or `/home`.
    pub mount_point: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    /// 0–100, rounded to one decimal.
    pub used_percent: f32,
}

/// Battery, when the machine has one. `state` is a stable lowercase
/// string (`charging`, `discharging`, `empty`, `full`, `unknown`);
/// desktops without a battery report `None`, not an error.
#[derive(Serialize)]
pub struct BatteryStatus {
    pub state: String,
    /// 0–100, one decimal.
    pub percent: f32,
}

#[derive(Serialize)]
pub struct SystemStatus {
    /// 0–100 across all CPUs (mean of per-core usage), one decimal.
    pub cpu_percent: f32,
    pub memory: RamStatus,
    pub disk: DiskStatus,
    pub battery: Option<BatteryStatus>,
    pub uptime_secs: u64,
}

/// Whole percents used, one decimal; a zero-size disk reports 0 rather
/// than dividing by zero.
fn used_percent(total_bytes: u64, free_bytes: u64) -> f32 {
    if total_bytes == 0 {
        return 0.0;
    }
    let used = total_bytes.saturating_sub(free_bytes) as f64;
    ((used / total_bytes as f64) * 1000.0).round() as f32 / 10.0
}

/// Index of the entry in `mounts` covering `path` most specifically
/// (longest mount prefix wins, so `/home/me` beats `/`). Pure so the
/// matching is unit-testable without a real disk layout.
fn longest_matching_mount(mounts: &[&Path], path: &Path) -> Option<usize> {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    mounts
        .iter()
        .enumerate()
        .filter_map(|(i, mount)| {
            resolved
                .starts_with(mount)
                .then_some((mount.as_os_str().len(), i))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, i)| i)
}

fn battery_status() -> Option<BatteryStatus> {
    use battery::units::ratio::percent;

    let manager = battery::Manager::new().ok()?;
    let battery = manager.batteries().ok()?.next()?.ok()?;
    let charge = battery.state_of_charge().get::<percent>();
    let state = match battery.state() {
        battery::State::Charging => "charging",
        battery::State::Discharging => "discharging",
        battery::State::Empty => "empty",
        battery::State::Full => "full",
        _ => "unknown",
    };
    let charge = (charge * 10.0).round() / 10.0;
    Some(BatteryStatus {
        state: state.to_string(),
        percent: charge,
    })
}

/// The real reading. Split out from the command so it can be exercised
/// without an `AppState`.
fn system_status(data_dir: &Path) -> Result<SystemStatus, String> {
    // CPU usage is a diff between two refreshes, so give it one interval
    // to measure across instead of reporting a zeroed first reading.
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::everything())
            .with_memory(MemoryRefreshKind::everything()),
    )
    .map_err(|e| format!("Jerry couldn't read how busy your computer is right now: {e}"))?;
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    sys.refresh_cpu_usage();

    let cpu_percent = ((sys.global_cpu_usage() as f64 * 10.0).round()) as f32 / 10.0;

    let disks = Disks::new_with_refreshed_list()
        .map_err(|e| format!("Jerry couldn't check how much disk space is free right now: {e}"))?;
    let mounts: Vec<&Path> = disks.iter().map(|d| d.mount_point()).collect();
    // Prefer the disk hosting Jerry's folder; fall back to the root disk.
    let index = longest_matching_mount(&mounts, data_dir)
        .or_else(|| mounts.iter().position(|m| *m == Path::new("/")))
        .ok_or_else(|| {
            "Jerry couldn't tell which disk Jerry's folder lives on. The status check failed — nothing is wrong with your files.".to_string()
        })?;
    let disk = &disks[index];

    let uptime_secs = System::uptime().map_err(|e| {
        format!("Jerry couldn't read how long your computer has been on right now: {e}")
    })?;

    Ok(SystemStatus {
        cpu_percent,
        memory: RamStatus {
            total_bytes: sys.total_memory(),
            used_bytes: sys.used_memory(),
            available_bytes: sys.available_memory(),
        },
        disk: DiskStatus {
            mount_point: disk.mount_point().to_string_lossy().into_owned(),
            total_bytes: disk.total_space(),
            free_bytes: disk.available_space(),
            used_percent: used_percent(disk.total_space(), disk.available_space()),
        },
        battery: battery_status(),
        uptime_secs,
    })
}

/// A read-only snapshot of how this computer is doing — CPU, memory,
/// disk, battery and uptime. Nothing here is stored or sent anywhere.
#[tauri::command]
pub fn get_system_status(state: State<'_, AppState>) -> Result<SystemStatus, String> {
    state.unlocked_key()?;
    system_status(&state.store.data_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn used_percent_handles_zero_disks_and_rounding() {
        assert_eq!(used_percent(0, 0), 0.0);
        assert_eq!(used_percent(1000, 1000), 0.0);
        assert_eq!(used_percent(1000, 0), 100.0);
        assert_eq!(used_percent(1000, 333), 66.7);
        // free > total (weird filesystem) must not go negative.
        assert_eq!(used_percent(1000, 5000), 0.0);
    }

    #[test]
    fn longest_matching_mount_prefers_the_deepest_match() {
        let mounts: Vec<&Path> = vec![
            Path::new("/"),
            Path::new("/home"),
            Path::new("/home/parvaans"),
        ];
        assert_eq!(
            longest_matching_mount(&mounts, Path::new("/home/parvaans/Documents/x")),
            Some(2)
        );
        assert_eq!(
            longest_matching_mount(&mounts, Path::new("/home/other/file")),
            Some(1)
        );
        assert_eq!(
            longest_matching_mount(&mounts, Path::new("/etc/passwd")),
            Some(0)
        );
        assert_eq!(longest_matching_mount(&[], Path::new("/")), None);
    }

    #[test]
    fn system_status_reports_real_numbers_on_this_machine() {
        let dir = tempfile::tempdir().unwrap();
        let status = system_status(dir.path()).unwrap();
        assert!(status.memory.total_bytes > 0);
        assert!(status.memory.used_bytes <= status.memory.total_bytes);
        assert!(status.memory.available_bytes <= status.memory.total_bytes);
        assert!(status.disk.total_bytes > 0);
        assert!((0.0..=100.0).contains(&status.disk.used_percent));
        assert!(status.disk.free_bytes <= status.disk.total_bytes);
        assert!(status.uptime_secs > 0);
        assert!((0.0..=100.0).contains(&status.cpu_percent));
        if let Some(b) = &status.battery {
            assert!((0.0..=100.0).contains(&b.percent));
            assert!(!b.state.is_empty());
        }
    }
}
