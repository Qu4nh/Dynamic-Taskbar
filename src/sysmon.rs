use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, Networks, RefreshKind, System};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Threading::{GetActiveProcessorGroupCount, GetSystemTimes};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemStats {
    pub cpu_percent: f32,
    pub cpu_history: Vec<f32>,
    pub ram_used_gb: f32,
    pub ram_total_gb: f32,
    pub ram_percent: f32,
    pub net_down_bps: u64,
    pub net_up_bps: u64,
    pub net_history: Vec<f32>,
    pub battery_percent: Option<u8>,
    pub is_charging: bool,
    pub on_ac_power: bool,
}

impl Default for SystemStats {
    fn default() -> Self {
        Self {
            cpu_percent: 0.0,
            cpu_history: vec![0.0; 28],
            ram_used_gb: 0.0,
            ram_total_gb: 0.0,
            ram_percent: 0.0,
            net_down_bps: 0,
            net_up_bps: 0,
            net_history: vec![0.0; 28],
            battery_percent: None,
            is_charging: false,
            on_ac_power: true,
        }
    }
}

pub struct SysMonCollector {
    sys: System,
    use_system_times: bool,
    previous_cpu_times: Option<CpuTimes>,
    cpu_percent: f32,
    networks: Networks,
    cpu_history: Vec<f32>,
    net_raw_history: VecDeque<u64>,
    last_sample_at: std::time::Instant,
}

impl SysMonCollector {
    pub fn new() -> Self {
        let previous_cpu_times = (unsafe { GetActiveProcessorGroupCount() } == 1)
            .then(CpuTimes::read).flatten();
        let use_system_times = previous_cpu_times.is_some();
        let refresh = RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram());
        let sys = System::new_with_specifics(if use_system_times {
            refresh
        } else {
            refresh.with_cpu(CpuRefreshKind::nothing().with_cpu_usage())
        });
        let networks = Networks::new_with_refreshed_list();
        Self {
            sys,
            use_system_times,
            previous_cpu_times,
            cpu_percent: 0.0,
            networks,
            cpu_history: vec![0.0; 28],
            net_raw_history: VecDeque::from(vec![0; 28]),
            last_sample_at: std::time::Instant::now(),
        }
    }

    pub fn sample(&mut self) -> SystemStats {
        let elapsed_secs = self.last_sample_at.elapsed().as_secs_f64().max(0.25);
        self.last_sample_at = std::time::Instant::now();

        if self.use_system_times {
            if let Some(current) = CpuTimes::read() {
                if let Some(previous) = self.previous_cpu_times.replace(current) {
                    self.cpu_percent = current.usage_since(previous).unwrap_or(self.cpu_percent);
                }
            }
        } else {
            self.sys.refresh_cpu_usage();
            self.cpu_percent = self.sys.global_cpu_usage().clamp(0.0, 100.0);
        }
        self.sys.refresh_memory();
        self.networks.refresh(true);

        let cpu = self.cpu_percent;
        if self.cpu_history.len() >= 28 {
            self.cpu_history.remove(0);
        }
        self.cpu_history.push((cpu * 10.0).round() / 10.0);

        let total_bytes = self.sys.total_memory();
        let used_bytes = self.sys.used_memory();
        let gib = 1024.0 * 1024.0 * 1024.0;
        let ram_total_gb = total_bytes as f32 / gib;
        let ram_used_gb = used_bytes as f32 / gib;
        let ram_percent = if total_bytes > 0 {
            ((used_bytes as f64 / total_bytes as f64) * 100.0) as f32
        } else {
            0.0
        };

        let mut total_rx: u64 = 0;
        let mut total_tx: u64 = 0;
        for (_iface, data) in &self.networks {
            total_rx = total_rx.saturating_add(data.received());
            total_tx = total_tx.saturating_add(data.transmitted());
        }
        let net_down_bps = (total_rx as f64 / elapsed_secs) as u64;
        let net_up_bps = (total_tx as f64 / elapsed_secs) as u64;
        let net_total_bps = net_down_bps.saturating_add(net_up_bps);
        if self.net_raw_history.len() >= 28 {
            self.net_raw_history.pop_front();
        }
        self.net_raw_history.push_back(net_total_bps);
        let net_peak = self
            .net_raw_history
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
            .max(64 * 1024) as f32;
        let net_history: Vec<f32> = self
            .net_raw_history
            .iter()
            .map(|&v| ((v as f32 / net_peak) * 100.0).clamp(0.0, 100.0))
            .collect();

        let (battery_percent, is_charging, on_ac_power) = read_power_status();

        SystemStats {
            cpu_percent: (cpu * 10.0).round() / 10.0,
            cpu_history: self.cpu_history.clone(),
            ram_used_gb: (ram_used_gb * 10.0).round() / 10.0,
            ram_total_gb: (ram_total_gb * 10.0).round() / 10.0,
            ram_percent: (ram_percent * 10.0).round() / 10.0,
            net_down_bps,
            net_up_bps,
            net_history,
            battery_percent,
            is_charging,
            on_ac_power,
        }
    }
}

#[derive(Clone, Copy)]
struct CpuTimes {
    idle: u64,
    total: u64,
}

impl CpuTimes {
    fn read() -> Option<Self> {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: GetSystemTimes writes one FILETIME to each supplied pointer.
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
        let ticks = |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        Some(Self {
            idle: ticks(idle),
            total: ticks(kernel) + ticks(user),
        })
    }

    fn usage_since(self, previous: Self) -> Option<f32> {
        let elapsed = self.total.checked_sub(previous.total)?;
        let idle = self.idle.checked_sub(previous.idle)?;
        (elapsed > 0).then(|| 100.0 * elapsed.saturating_sub(idle) as f32 / elapsed as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::CpuTimes;

    #[test]
    fn cpu_usage_uses_deltas_and_excludes_idle_kernel_time() {
        let first = CpuTimes { idle: 800, total: 1000 };
        let second = CpuTimes { idle: 875, total: 1100 };
        assert_eq!(second.usage_since(first), Some(25.0));
        assert_eq!(first.usage_since(first), None);
        assert_eq!(first.usage_since(second), None);
    }
}

fn read_power_status() -> (Option<u8>, bool, bool) {
    let mut sps = SYSTEM_POWER_STATUS::default();
    let ok = unsafe { GetSystemPowerStatus(&mut sps).is_ok() };
    if !ok {
        return (None, false, true);
    }

    let has_battery = (sps.BatteryFlag & 128) == 0 && sps.BatteryFlag != 255;
    let battery_percent = if has_battery && sps.BatteryLifePercent <= 100 {
        Some(sps.BatteryLifePercent)
    } else {
        None
    };
    let is_charging = (sps.BatteryFlag & 8) != 0;
    let on_ac_power = sps.ACLineStatus == 1;
    (battery_percent, is_charging, on_ac_power)
}
