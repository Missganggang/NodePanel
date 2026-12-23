//! CPU, memory, disk and network readings for the dashboard.

use crate::shared::SystemStats;
use std::{path::PathBuf, time::Instant};
use sysinfo::{Disks, Networks, System};

pub struct SystemMonitor {
    system: Option<System>,
    networks: Option<Networks>,
    last: Instant,
    data_dir: PathBuf,
}

impl SystemMonitor {
    pub fn new(data_dir: PathBuf) -> Self {
        let mut system = System::new().ok();
        // CPU usage is a difference between two readings; this is the first.
        if let Some(system) = &mut system {
            system.refresh_cpu_usage();
        }
        Self {
            system,
            networks: Networks::new_with_refreshed_list().ok(),
            last: Instant::now(),
            data_dir,
        }
    }

    pub fn read(&mut self) -> SystemStats {
        let elapsed = self.last.elapsed().as_secs_f64().max(0.1);
        self.last = Instant::now();
        let (mut rx, mut tx) = (0, 0);
        if let Some(networks) = &mut self.networks {
            networks.refresh(true);
            for (name, data) in networks.iter() {
                if is_physical(&name.to_string_lossy()) {
                    rx += data.received();
                    tx += data.transmitted();
                }
            }
        }
        let (disk_used, disk_total) = self.disk();
        let mut stats = SystemStats {
            load1: System::load_average().map(|l| l.one).unwrap_or_default(),
            disk_used,
            disk_total,
            net_rx_rate: (rx as f64 / elapsed) as u64,
            net_tx_rate: (tx as f64 / elapsed) as u64,
            uptime_secs: System::uptime().unwrap_or_default(),
            ..Default::default()
        };
        if let Some(system) = &mut self.system {
            system.refresh_cpu_usage();
            system.refresh_memory();
            stats.cpu_percent = system.global_cpu_usage();
            stats.cpu_cores = system.cpus().len();
            stats.mem_used = system.used_memory();
            stats.mem_total = system.total_memory();
        }
        stats
    }

    /// The disk NodePanel's own data lives on.
    fn disk(&self) -> (u64, u64) {
        let Ok(disks) = Disks::new_with_refreshed_list() else { return (0, 0) };
        disks
            .iter()
            .filter(|d| self.data_dir.starts_with(d.mount_point()))
            .max_by_key(|d| d.mount_point().as_os_str().len())
            .map(|d| (d.total_space().saturating_sub(d.available_space()), d.total_space()))
            .unwrap_or_default()
    }
}

/// Virtual interfaces repeat traffic that already crossed a real one.
fn is_physical(name: &str) -> bool {
    !["lo", "docker", "veth", "br-", "virbr", "tun", "tap", "wg", "Loopback"]
        .iter()
        .any(|p| name.starts_with(p))
}
